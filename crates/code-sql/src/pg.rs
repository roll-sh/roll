//! The Postgres backend: a pool of connections driven by a runtime of this crate's own.
//!
//! Callers block on their requests with `futures::executor::block_on`: a client request only
//! talks to its connection's task through channels, and that task runs on our runtime, so this
//! works from any thread, inside another runtime's tasks included, and can't deadlock it.

use crate::away::{Failed, LOOK_UP, Server, Wonders};
use crate::{Error, Isolation, PgOptions, Result, ValueRef, translate};
use bytes::{BufMut, BytesMut};
use parking_lot::{Condvar, Mutex};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio_postgres::config::SslMode;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{FromSql, IsNull, ToSql, Type, to_sql_checked};
use tokio_postgres::{Client, NoTls, Statement};
use tokio_postgres_rustls::MakeRustlsConnect;
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::CertificateDer;
use tokio_rustls::rustls::pki_types::pem::PemObject;

/// Prepared statements kept per connection. Each takes some 20 KB at the server, and a connection that goes from pool to pool gets to
/// know all products': 23 MB with 512 of them, 15 with 64, for one more round trip with every third or fourth statement.
const STATEMENTS: usize = 64;
/// Times a write is re-run after serialization failures and deadlocks.
const MAX_CONFLICT_RETRIES: u32 = 40;
/// Times a read or a write is re-run after its connection dropped (before any commit), backing
/// off from 50 ms to 2 s: about 10 s in all, enough to ride out a Postgres failover or restart.
const MAX_CONNECTION_RETRIES: u32 = 10;
/// Rows pipelined at once by `execute_many`.
const PIPELINE: usize = 1024;
/// Longest a connection takes to be opened, logged in and set up.
pub(crate) const OPENING: Duration = Duration::from_secs(15);

pub(crate) fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("code-sql-pg")
            .enable_all()
            .build()
            .expect("the Postgres runtime starts")
    })
}

/// Run `f` on our runtime and wait for it from any thread.
fn run<F>(f: F) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match futures::executor::block_on(rt().spawn(f)) {
        Ok(v) => v,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

/// A task that ends when nobody waits for it any more.
struct Ends<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for Ends<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The server and login of `config`: one for every pool to it (as with [`Listeners`] and [`Cap`]).
fn server_of(config: &tokio_postgres::Config, tls: &Option<MakeRustlsConnect>, url: String, patience: crate::Patience) -> Arc<Server> {
    static ALL: OnceLock<Mutex<HashMap<String, std::sync::Weak<Server>>>> = OnceLock::new();
    let mut all = ALL.get_or_init(Default::default).lock();
    all.retain(|_, v| v.strong_count() > 0);
    let entry = all.entry(server_key(config)).or_default();
    if let Some(s) = entry.upgrade() {
        return s;
    }
    let (mut config, tls) = (config.clone(), tls.clone());
    config.application_name("roll: is it there");
    // Outside the cap, for a moment: a server that says it has no room for it has answered.
    let check = Box::new(move || {
        let (config, tls) = (config.clone(), tls.clone());
        Box::pin(async move {
            let asked = async {
                let client = match tls {
                    Some(t) => {
                        let (client, conn) = config.connect(t).await?;
                        tokio::spawn(conn);
                        client
                    }
                    None => {
                        let (client, conn) = config.connect(NoTls).await?;
                        tokio::spawn(conn);
                        client
                    }
                };
                client.simple_query("SELECT 1").await.map(drop)
            };
            asked.await.map_or_else(|e: tokio_postgres::Error| e.as_db_error().is_some(), |()| true)
        }) as std::pin::Pin<Box<dyn Future<Output = bool> + Send>>
    });
    let s = Server::new(url, patience, check);
    *entry = Arc::downgrade(&s);
    s
}

pub(crate) fn describe(e: &tokio_postgres::Error) -> String {
    match e.as_db_error() {
        Some(db) => {
            let mut s = format!("postgres {}: {}", db.code().code(), db.message());
            if let Some(d) = db.detail() {
                s.push_str(&format!(" ({d})"));
            }
            s
        }
        None => {
            let mut s = format!("postgres: {e}");
            let mut src = std::error::Error::source(e);
            while let Some(c) = src {
                s.push_str(&format!(": {c}"));
                src = c.source();
            }
            s
        }
    }
}

fn redact(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(s), Some(at)) if at > s => format!("{}://…@{}", &url[..s], &url[at + 1..]),
        _ => url.to_string(),
    }
}

pub(crate) fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// A Postgres URL (or key=value string) as libpq reads it, for tokio-postgres, with the TLS that
/// goes with its `sslmode` (`None` for `disable`) trusting the system's roots and `ca` (PEM).
///
/// tokio-postgres knows `sslmode` `disable`, `prefer` and `require` only and refuses parameters it
/// doesn't know, while managed Postgres hands out `sslmode=verify-full&sslrootcert=system`
/// (PlanetScale, Neon, libpq 16+). Our TLS always verifies the chain and the host name, so
/// `verify-ca` and `verify-full` are `require` here; `sslrootcert=system` is the roots we load
/// anyway, and `sslrootcert=<path>` is more CA certificates, like `ca`.
pub fn pg_config(url: &str, ca: Option<&std::path::Path>) -> Result<(tokio_postgres::Config, Option<MakeRustlsConnect>)> {
    let (base, query) = match url.split_once('?') {
        Some((b, q)) if url.starts_with("postgres://") || url.starts_with("postgresql://") => (b, q),
        _ => (url, ""),
    };
    let mut root_cert = None;
    let mut kept = Vec::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        match pair.split_once('=') {
            Some(("sslmode", "verify-ca" | "verify-full")) => kept.push("sslmode=require"),
            Some(("sslrootcert", "system")) => {}
            Some(("sslrootcert", path)) => root_cert = Some(std::path::PathBuf::from(path)),
            _ => kept.push(pair),
        }
    }
    let url = if kept.is_empty() { base.to_string() } else { format!("{base}?{}", kept.join("&")) };
    let config: tokio_postgres::Config = url.parse().map_err(|e| Error::Other(format!("bad Postgres URL {}: {e}", redact(&url))))?;
    let tls = match config.get_ssl_mode() {
        SslMode::Disable => None,
        _ => Some(MakeRustlsConnect::new(tls_config([ca, root_cert.as_deref()].into_iter().flatten())?)),
    };
    Ok((config, tls))
}

fn tls_config<'a>(cas: impl Iterator<Item = &'a std::path::Path>) -> Result<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    for c in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(c);
    }
    for ca in cas {
        let certs = CertificateDer::pem_file_iter(ca).map_err(|e| Error::Other(format!("{}: reading CA certificates: {e}", ca.display())))?;
        for c in certs {
            let c = c.map_err(|e| Error::Other(format!("{}: bad CA certificate: {e}", ca.display())))?;
            roots.add(c).map_err(|e| Error::Other(format!("{}: bad CA certificate: {e}", ca.display())))?;
        }
    }
    let provider = roll_tls::provider(rustls::crypto::ring::default_provider);
    Ok(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| Error::Other(format!("TLS: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

enum Outcome {
    Committed,
    Aborted,
    Unknown(String),
}

pub(crate) struct Pool {
    inner: Arc<PoolInner>,
}

/// How a pool's sessions log in, and what they're for. Those of another pool can become this one's if all of it is the same.
#[derive(PartialEq)]
struct Login {
    /// (With the password: never shown.)
    url: String,
    ca: Option<std::path::PathBuf>,
    /// The cluster's own (its leases): it isn't counted among those who wait, however many they are.
    membership: bool,
    /// Every session is `default_transaction_read_only` (a read region's replica: lib.rs,
    /// [`crate::Db::connect_read_only`]).
    read_only: bool,
    /// [`PgOptions::hands_on_for`].
    hands_on_for: Duration,
}

struct PoolInner {
    login: Arc<Login>,
    config: tokio_postgres::Config,
    tls: Option<MakeRustlsConnect>,
    schema: Arc<str>,
    opts: PgOptions,
    url: String,
    state: Mutex<PoolState>,
    freed: Condvar,
    listeners: Arc<Listeners>,
    /// The process's cap on connections to this server, shared with every other pool to it
    /// ([`limit_connections`]).
    cap: Option<Arc<Cap>>,
    server: Arc<Server>,
}

/// The connections a pool has opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Opened {
    pub connections: u64,
    /// So many of them once an idle one had been closed for it, as the process had all it may have ([`limit_connections`]).
    pub in_place: u64,
    /// Not opened: so often it got another pool's idle one instead.
    pub handed: u64,
    /// How long they took to log in, all together. (Not the wait for a place.)
    pub took: Duration,
    /// So often somebody had to wait for a connection, as the pool had none idle: for a place, a login or one that comes back.
    pub waits: u64,
    /// How long, all together.
    pub waited: Duration,
}

impl Opened {
    /// What came since `was`.
    pub fn since(self, was: Opened) -> Opened {
        Opened { connections: self.connections - was.connections, in_place: self.in_place - was.in_place, handed: self.handed - was.handed, took: self.took - was.took, waits: self.waits - was.waits, waited: self.waited - was.waited }
    }
}

impl std::ops::AddAssign for Opened {
    fn add_assign(&mut self, more: Opened) {
        *self = Opened { connections: self.connections + more.connections, in_place: self.in_place + more.in_place, handed: self.handed + more.handed, took: self.took + more.took, waits: self.waits + more.waits, waited: self.waited + more.waited };
    }
}

/// The longest that somebody waited for a connection of each pool since this was asked last.
static LONGEST: Mutex<BTreeMap<Arc<str>, Duration>> = Mutex::new(BTreeMap::new());

pub fn longest_waits() -> BTreeMap<Arc<str>, Duration> {
    std::mem::take(&mut *LONGEST.lock())
}

static OPENED: Mutex<BTreeMap<Arc<str>, Opened>> = Mutex::new(BTreeMap::new());

/// Since this process began, by the pools' schemas. (Without the connections that LISTEN and those that ask whether a server is there.)
pub fn opened_so_far() -> BTreeMap<Arc<str>, Opened> {
    OPENED.lock().clone()
}

struct PoolState {
    idle: Vec<PgConn>,
    open: usize,
    /// Bumped when a connection turns out dead: idle connections opened before then are dropped
    /// rather than handed out (a server restart kills them all, and they don't know yet).
    generation: u64,
}

/// Do what may take seconds, as a statement can: the Tokio worker is handed on meanwhile, so that unrelated work (in particular
/// /healthz and the supervisor's readiness signals) is still polled.
pub fn blocking<T>(f: impl FnOnce() -> T) -> T {
    steps::aside(f)
}

/// A session that nobody is behind any more ends: after `silent` when its transaction hears nothing (a node that is gone without a
/// word), and within [`LOOKS`] in the middle of a statement, or of its wait for a lock, when its connection is closed.
pub async fn ends_alone(client: &Client, silent: Duration) -> std::result::Result<(), tokio_postgres::Error> {
    set_each(client, [("idle_in_transaction_session_timeout", silent), CHECKS]).await.map(drop)
}

/// Each setting by itself, all in one round trip, and whether the database took them. One that it refuses is told of once, and its
/// sessions go on without it.
pub async fn set_each<const N: usize>(client: &Client, settings: [(&'static str, Duration); N]) -> std::result::Result<bool, tokio_postgres::Error> {
    static REFUSED: Mutex<Vec<&str>> = Mutex::new(Vec::new());
    let set = settings.map(|(name, to)| async move { (name, client.batch_execute(&format!("SET {name} = {}", to.as_millis())).await) });
    let mut all = true;
    for (name, done) in futures::future::join_all(set).await {
        match done {
            Err(e) if e.as_db_error().is_some() && !ends_session(&e) => {
                all = false;
                let mut refused = REFUSED.lock();
                if !refused.contains(&name) {
                    refused.push(name);
                    tracing::warn!(setting = name, error = %describe(&e), "the database refuses a setting: its sessions go on without it");
                }
            }
            done => done?,
        }
    }
    Ok(all)
}

/// So often Postgres looks whether a session's connection is still open while it works.
const LOOKS: Duration = Duration::from_secs(5);
const CHECKS: (&str, Duration) = ("client_connection_check_interval", LOOKS);

/// A lock that somebody may hold while they ask the database: who waits for it waits as long, and as [`blocking`] does.
pub fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.try_lock() {
        Err(std::sync::TryLockError::WouldBlock) => blocking(|| m.lock()).unwrap(),
        g => g.unwrap(),
    }
}

/// How long a process may take to start before a caller that waits for a connection gives up. All products' starts go through what
/// connections it may have then, which are few beside a process that still serves, and one that gives up ends the whole start. For the
/// start as a whole, and less than the supervisor gives it (`ROLL_SWAP_READY_TIMEOUT`, 180 s), which only says that it took too long.
const STARTS_WITHIN: Duration = Duration::from_secs(150);

static STARTING: AtomicBool = AtomicBool::new(false);
static STARTED: Mutex<Option<Instant>> = Mutex::new(None);
static READY: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Whether the process is starting: until it's ready, its callers wait longer for a connection ([`PgOptions::acquire_timeout`] is for
/// those that somebody waits for).
pub fn starting(yes: bool) {
    *STARTED.lock() = yes.then(Instant::now);
    STARTING.store(yes, Ordering::Release);
    READY.notify_waiters();
}

/// Once the process has started, at once if it isn't starting: before the first round of what is done now and then, so that a start
/// has its few connections to itself.
pub async fn started() {
    loop {
        let mut ready = std::pin::pin!(READY.notified());
        ready.as_mut().enable();
        if !STARTING.load(Ordering::Acquire) {
            return;
        }
        ready.await;
    }
}

/// How long a caller that comes now waits for a connection: `most`, and while the process starts for what the start has left, if that's more.
fn waits_for(most: Duration) -> Duration {
    if !STARTING.load(Ordering::Acquire) {
        return most;
    }
    STARTED.lock().map_or(most, |at| within_start(at.elapsed(), most))
}

fn within_start(gone: Duration, most: Duration) -> Duration {
    STARTS_WITHIN.saturating_sub(gone).max(most)
}

/// Nobody got a connection within `waited`: said here if it's the start that ends with it, as whose it was.
fn waited_out(schema: &str, waited: Duration) -> Error {
    if STARTING.load(Ordering::Acquire) {
        tracing::warn!(schema, waited_s = waited.as_secs(), "no database connection was free while the process starts");
    }
    Error::PoolTimeout(waited)
}

/// How long a schema step waits for a lock before it lets go of those it has (writers wait behind it meanwhile; it pauses for twice as
/// long), and how long it goes on trying.
const LOCK_WAIT: Duration = Duration::from_millis(500);
const SCHEMA_WAIT: Duration = Duration::from_secs(60);

fn application(schema: &str) -> String {
    format!("roll-code {schema}")
}

impl Pool {
    pub(crate) fn connect(url: &str, schema: &str, opts: PgOptions, membership: bool, read_only: bool) -> Result<Pool> {
        let (mut config, tls) = pg_config(url, opts.ca.as_deref())?;
        config
            .connect_timeout(Duration::from_secs(10))
            .keepalives(true)
            .keepalives_idle(Duration::from_secs(15))
            .keepalives_interval(Duration::from_secs(5))
            .keepalives_retries(3)
            .tcp_user_timeout(Duration::from_secs(30));
        if schema.is_empty() || schema.len() > 63 || !schema.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(Error::Other(format!("bad schema name {schema:?}: use 1-63 letters, digits and _")));
        }
        // Which schema a connection serves shows in pg_stat_activity.
        config.application_name(application(schema));
        let mut cap = cap_for(&config);
        if membership && let Some(shared) = &cap {
            cap = Some(shared.membership()?);
        }
        let listeners = Listeners::shared(&config);
        let server = server_of(&config, &tls, redact(url), opts.patience);
        let pool = Pool {
            inner: Arc::new(PoolInner {
                login: Arc::new(Login { url: url.into(), ca: opts.ca.clone(), membership, read_only, hands_on_for: opts.hands_on_for }),
                config,
                tls,
                schema: schema.into(),
                opts,
                url: redact(url),
                state: Mutex::new(PoolState { idle: Vec::new(), open: 0, generation: 0 }),
                freed: Condvar::new(),
                listeners,
                cap,
                server,
            }),
        };
        if let Some(cap) = &pool.inner.cap {
            cap.pools.lock().push(Arc::downgrade(&pool.inner));
        }
        if !membership {
            rt().spawn(PoolInner::let_go(Arc::downgrade(&pool.inner), pool.inner.server.away()));
        }
        // Connect now, so a bad URL fails at startup, and make sure the schema exists. Nodes
        // starting together may race to create it. A read-only pool creates nothing: the schema
        // is the home's, and a replica can't.
        let _call = membership.then(crate::away::apart);
        let first = pool.inner.open_conn(false, 0)?;
        if read_only {
            return Ok(pool);
        }
        let create = format!("CREATE SCHEMA IF NOT EXISTS {}", quote_ident(schema));
        if let Err(e) = first.wait(first.client.batch_execute(&create))
            && !matches!(e.code(), Some("23505" | "42P06"))
        {
            return Err(e.into());
        }
        drop(first);
        Ok(pool)
    }

    pub(crate) fn schema(&self) -> &str {
        &self.inner.schema
    }

    fn get(&self) -> Result<Lease<'_>> {
        let (began, mut waits) = (Instant::now(), false);
        let got = self.get_one(&mut waits);
        if waits {
            let waited = began.elapsed();
            self.inner.counts(|o| {
                o.waits += 1;
                o.waited += waited;
            });
            let mut longest = LONGEST.lock();
            let its = longest.entry(self.inner.schema.clone()).or_default();
            *its = waited.max(*its);
        }
        got
    }

    /// `waits`: none was idle.
    fn get_one(&self, waits: &mut bool) -> Result<Lease<'_>> {
        let inner = &*self.inner;
        let most = waits_for(inner.opts.acquire_timeout);
        let turn = turn(most)?;
        let deadline = Instant::now() + most;
        inner.here()?;
        let mut st = inner.state.lock();
        loop {
            while let Some(c) = st.idle.pop() {
                if !c.client.is_closed() && c.generation >= st.generation && inner.owns(&c) {
                    return Ok(Lease::new(inner, c, turn));
                }
                st.open -= 1;
            }
            *waits = true;
            if st.open < inner.opts.max_connections.max(1) {
                st.open += 1;
                let generation = st.generation;
                drop(st);
                return match inner.open_conn(true, generation).and_then(|c| if inner.owns(&c) { Ok(c) } else { Err(Error::Other("a database connection was another product's".into())) }) {
                    Ok(c) => Ok(Lease::new(inner, c, turn)),
                    Err(e) => {
                        inner.state.lock().open -= 1;
                        inner.freed.notify_one();
                        Err(e)
                    }
                };
            }
            // In line, whoever waited longest first: it's only left with a connection, at the deadline, or once the server is away. (Whoever
            // has the connections asks whether it is; [`PoolInner::let_go`].)
            if let Err(e) = inner.here() {
                inner.freed.notify_one();
                return Err(e);
            }
            if inner.freed.wait_until(&mut st, deadline).timed_out() {
                return Err(waited_out(&inner.schema, most));
            }
        }
    }

    /// A connection; `None` after a failed attempt to open one that's worth retrying (the
    /// server restarting, a connection killed while it was being set up), having waited.
    fn lease(&self, drops: &mut u32) -> Option<Result<Lease<'_>>> {
        let (before, began) = (self.inner.server.answers(), Instant::now());
        let got = self.get();
        if began.elapsed() > LONG
            && let Some(has) = HAS.with_borrow(|has| has.iter().rev().nth(got.is_ok() as usize).cloned())
        {
            tracing::warn!(%has, wants = %self.inner.schema, waited_s = began.elapsed().as_secs(), "a caller that has a database connection waited long for another");
        }
        match got {
            Ok(l) => Some(Ok(l)),
            Err(Error::Postgres(e)) if *drops < MAX_CONNECTION_RETRIES => {
                *drops += 1;
                tracing::warn!(db = %self.inner.url, attempt = *drops, error = %describe(&e), "can't open a database connection; retrying");
                self.inner.server.look_unless_answered(before);
                self.reconnect_backoff(*drops);
                None
            }
            Err(e) => Some(Err(e)),
        }
    }

    pub(crate) fn read<T, E: From<Error>>(&self, f: impl FnMut(&PgConn) -> Result<T, E>) -> Result<T, E> {
        blocking(|| {
            let _call = self.inner.enter()?;
            self.read_sync(f)
        })
    }

    pub(crate) fn write<T, E: From<Error>>(&self, iso: Isolation, f: impl FnMut(&PgConn) -> Result<T, E>) -> Result<T, E> {
        blocking(|| {
            let _call = self.inner.enter()?;
            self.write_sync(iso, f)
        })
    }

    fn read_sync<T, E: From<Error>>(&self, mut f: impl FnMut(&PgConn) -> Result<T, E>) -> Result<T, E> {
        let mut attempt = 0;
        loop {
            let lease = match self.lease(&mut attempt) {
                Some(l) => l?,
                None => continue,
            };
            let c = lease.conn();
            c.reset_flags();
            match f(c) {
                Ok(v) => return Ok(v),
                Err(e) => {
                    if c.broken.get() && attempt < MAX_CONNECTION_RETRIES {
                        attempt += 1;
                        tracing::warn!(db = %self.inner.url, attempt, "database connection lost during a read; retrying");
                        drop(lease);
                        self.reconnect_backoff(attempt);
                        continue;
                    }
                    return Err(e);
                }
            }
        }
    }

    fn write_sync<T, E: From<Error>>(&self, iso: Isolation, mut f: impl FnMut(&PgConn) -> Result<T, E>) -> Result<T, E> {
        let begin = match iso {
            Isolation::Serializable => "BEGIN ISOLATION LEVEL SERIALIZABLE",
            Isolation::ReadCommitted => "BEGIN ISOLATION LEVEL READ COMMITTED",
        };
        let (mut conflicts, mut drops) = (0, 0);
        // What attempts that lost claimed (`Conn::claim`): the next one holds their locks from
        // before its snapshot.
        let mut claimed: Vec<i64> = Vec::new();
        // One that was silent for too long is as a rule so again: it has one more try, not as many as one that lost its connection.
        let silent = Cell::new(false);
        let silent_again = |c: &PgConn| {
            c.session.cut.load(Ordering::SeqCst) && {
                tracing::warn!(schema = %self.inner.schema, "the database ended a write that did something else for over {} s", self.inner.opts.silent_within.as_secs());
                silent.replace(true)
            }
        };
        loop {
            let lease = match self.lease(&mut drops) {
                Some(l) => l?,
                None => continue,
            };
            let c = lease.conn();
            c.reset_flags();
            c.read_committed.set(iso == Isolation::ReadCommitted);
            let again = |c: &PgConn, conflicts: &mut u32, drops: &mut u32| -> bool {
                if c.broken.get() {
                    *drops += 1;
                    !silent_again(c) && *drops <= MAX_CONNECTION_RETRIES
                } else if c.conflict.get() {
                    *conflicts += 1;
                    *conflicts <= MAX_CONFLICT_RETRIES
                } else {
                    false
                }
            };
            if !claimed.is_empty() {
                // Released when the lease ends (or with the session, if it broke).
                *c.held.borrow_mut() = claimed.clone();
                let lock: String = claimed.iter().map(|k| format!("SELECT pg_advisory_lock({k});")).collect();
                if let Err(e) = c.wait(c.client.batch_execute(&lock)) {
                    let e = c.note(e);
                    if again(c, &mut conflicts, &mut drops) {
                        let broken = c.broken.get();
                        drop(lease);
                        self.pause(broken, drops, conflicts);
                        continue;
                    }
                    return Err(e.into());
                }
            }
            // The transaction's id comes back with BEGIN (one round trip), so if the connection
            // drops during COMMIT we can ask whether it committed.
            // (Set before it's sent: the BEGIN may have worked and what follows not. Then the connection isn't anybody's any more.)
            c.in_tx.set(true);
            let xid = match c.wait(c.client.simple_query(&format!("{begin}; SELECT pg_current_xact_id()::text"))) {
                Ok(msgs) => msgs.iter().find_map(|m| match m {
                    tokio_postgres::SimpleQueryMessage::Row(r) => r.get(0).map(str::to_string),
                    _ => None,
                }),
                Err(e) => {
                    let e = c.note(e);
                    if again(c, &mut conflicts, &mut drops) {
                        let broken = c.broken.get();
                        drop(lease);
                        self.pause(broken, drops, conflicts);
                        continue;
                    }
                    return Err(e.into());
                }
            };
            let out = f(c);
            for k in c.claims.borrow_mut().drain(..) {
                if !claimed.contains(&k) {
                    claimed.push(k);
                }
            }
            claimed.sort_unstable();
            let out = match out {
                Ok(v) if c.failed.borrow().is_some() => {
                    // A statement failed and `f` carried on: Postgres has aborted the transaction,
                    // and COMMIT would silently roll it back. Never report that as success.
                    let first = c.failed.borrow_mut().take();
                    drop(v);
                    match first {
                        Some(e @ Error::Unfit(_)) => Err(e),
                        first => Err(Error::Other(format!("a statement failed inside the transaction, so nothing was written: {}", first.map(|e| e.to_string()).unwrap_or_default()))),
                    }
                }
                Ok(v) => match c.commit() {
                    Ok(()) => {
                        c.in_tx.set(false);
                        return Ok(v);
                    }
                    Err(e) => {
                        let e = c.note(e);
                        if c.broken.get() {
                            // The COMMIT may have reached the server: ask it, on another
                            // connection, what became of the transaction.
                            let silent_again = silent_again(c);
                            drop(lease);
                            match self.commit_status(xid.as_deref()) {
                                Outcome::Committed => return Ok(v),
                                Outcome::Aborted if drops < MAX_CONNECTION_RETRIES && !silent_again => {
                                    drops += 1;
                                    continue;
                                }
                                Outcome::Aborted => return Err(e.into()),
                                Outcome::Unknown(why) => return Err(Error::CommitUnknown(format!("{e}; {why}")).into()),
                            }
                        }
                        // The server answered: the transaction was rolled back.
                        c.in_tx.set(false);
                        if again(c, &mut conflicts, &mut drops) {
                            drop(lease);
                            backoff(conflicts);
                            continue;
                        }
                        return Err(e.into());
                    }
                },
                Err(e) => {
                    if !c.broken.get() {
                        match c.wait(c.client.batch_execute("ROLLBACK")) {
                            Ok(()) => c.in_tx.set(false),
                            Err(e) => drop(c.note(e)),
                        }
                    }
                    if again(c, &mut conflicts, &mut drops) {
                        let broken = c.broken.get();
                        drop(lease);
                        self.pause(broken, drops, conflicts);
                        continue;
                    }
                    return Err(e);
                }
            };
            // Only the failed-statement case gets here.
            if !c.broken.get() {
                match c.wait(c.client.batch_execute("ROLLBACK")) {
                    Ok(()) => c.in_tx.set(false),
                    Err(e) => drop(c.note(e)),
                }
            }
            if again(c, &mut conflicts, &mut drops) {
                let broken = c.broken.get();
                drop(lease);
                self.pause(broken, drops, conflicts);
                continue;
            }
            return out.map_err(E::from);
        }
    }

    /// What became of transaction `xid` whose COMMIT got no answer. Waits for the server for up
    /// to about 15 s.
    fn commit_status(&self, xid: Option<&str>) -> Outcome {
        let Some(xid) = xid else { return Outcome::Unknown("its transaction id isn't known".into()) };
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut attempt = 0;
        while Instant::now() < deadline {
            attempt += 1;
            let lease = match self.get() {
                Ok(l) => l,
                Err(_) => {
                    std::thread::sleep(backoff_before(attempt));
                    continue;
                }
            };
            let c = lease.conn();
            c.reset_flags();
            let status = c.query("SELECT pg_xact_status(CAST(CAST(? AS TEXT) AS xid8))", &[ValueRef::Text(xid)]);
            match status {
                Ok(rows) => match rows.first().and_then(|r| r.get::<_, Option<&str>>(0)) {
                    Some("committed") => return Outcome::Committed,
                    Some("aborted") => return Outcome::Aborted,
                    // Its backend is still finishing it.
                    Some(_) => std::thread::sleep(Duration::from_millis(100)),
                    None => return Outcome::Unknown(format!("Postgres no longer knows transaction {xid}")),
                },
                // A transaction id "in the future": this server never saw it (a failover to a
                // replica that didn't get it), so it didn't commit here.
                Err(e) if e.code() == Some("22023") => return Outcome::Aborted,
                Err(_) => {
                    drop(lease);
                    std::thread::sleep(backoff_before(attempt));
                }
            }
        }
        Outcome::Unknown("couldn't reach Postgres to find out".into())
    }

    /// A read-committed write under the schema's advisory lock: schema changes and migrations,
    /// one node at a time.
    pub(crate) fn locked<T>(&self, mut f: impl FnMut(&PgConn) -> Result<T>) -> Result<T> {
        let key = schema_lock_key(&self.inner.schema);
        self.write(Isolation::ReadCommitted, |c| {
            c.execute("SELECT pg_advisory_xact_lock(?)", &[ValueRef::Int(key)])?;
            f(c)
        })
    }

    /// Run `statements`, but for those that make a table or an index `IF NOT EXISTS` and find it there: Postgres would wait for every
    /// open write on an index's table first, and let nobody else write to it meanwhile. As a rule a start finds everything there.
    ///
    /// The others run in order, in one transaction, one node at a time. They wait only shortly for a lock, and then let go of all they
    /// have and try again: whoever writes to those tables goes on in between, and so does who else needs the connection. (So a step
    /// never drops or renames what it makes `IF NOT EXISTS` further on: that would be there still when it's looked up. A migration does.)
    pub(crate) fn ensure_schema(&self, statements: &[String]) -> Result<()> {
        let made = |s: &String| translate::made_if_missing(s);
        let there: std::collections::HashSet<(bool, String)> = match statements.iter().any(|s| made(s).is_some()) {
            true => self
                .read::<_, Error>(|c| {
                    c.query(
                        "SELECT c.relkind IN ('i', 'I'), CAST(c.relname AS TEXT) FROM pg_catalog.pg_class c
                         LEFT JOIN pg_catalog.pg_index i ON i.indexrelid = c.oid
                         WHERE c.relnamespace = CAST(current_schema() AS regnamespace) AND c.relkind IN ('r', 'p', 'i', 'I') AND i.indisvalid IS NOT FALSE",
                        &[],
                    )
                })?
                .iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect(),
            false => Default::default(),
        };
        let missing: Vec<&String> = statements.iter().filter(|s| made(s).is_none_or(|m| !there.contains(&m))).collect();
        if missing.is_empty() {
            return Ok(());
        }
        let (key, until) = (schema_lock_key(&self.inner.schema), Instant::now() + SCHEMA_WAIT);
        loop {
            let done = self.write(Isolation::ReadCommitted, |c| {
                c.batch(&format!("SET LOCAL lock_timeout = {}", LOCK_WAIT.as_millis()))?;
                c.execute("SELECT pg_advisory_xact_lock(?)", &[ValueRef::Int(key)])?;
                missing.iter().try_for_each(|s| c.batch(s))
            });
            match done {
                Err(Error::Postgres(e)) if e.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) && Instant::now() < until => {
                    tracing::info!(schema = %self.inner.schema, "its tables are in use: what's missing in the schema is made in a moment");
                    blocking(|| std::thread::sleep(LOCK_WAIT * 2));
                }
                done => return done,
            }
        }
    }

    pub(crate) fn worker(&self, queue: &str) -> tokio::sync::watch::Receiver<u64> {
        self.listen(&worker_channel(schema_lock_key(self.schema()) as u64, queue))
    }

    pub(crate) fn listen(&self, channel: &str) -> tokio::sync::watch::Receiver<u64> {
        let inner = &self.inner;
        let mut channels = inner.listeners.channels.lock();
        if let Some(tx) = channels.get(channel) {
            return tx.subscribe();
        }
        let (tx, rx) = tokio::sync::watch::channel(0);
        if channels.is_empty() {
            rt().spawn(listen_loop(inner.config.clone(), inner.tls.clone(), inner.url.clone(), inner.listeners.clone(), inner.cap.clone(), inner.server.clone()));
        }
        channels.insert(channel.to_owned(), tx);
        inner.listeners.added.notify_one();
        rx
    }
}

/// All pools on the same database (including other products' schemas) share one session.
#[derive(Default)]
struct Listeners {
    channels: Mutex<HashMap<String, tokio::sync::watch::Sender<u64>>>,
    added: tokio::sync::Notify,
}

impl Listeners {
    fn shared(config: &tokio_postgres::Config) -> Arc<Self> {
        static ALL: OnceLock<Mutex<HashMap<String, std::sync::Weak<Listeners>>>> = OnceLock::new();
        let mut all = ALL.get_or_init(Default::default).lock();
        all.retain(|_, v| v.strong_count() > 0);
        let entry = all.entry(server_key(config)).or_default();
        if let Some(l) = entry.upgrade() {
            return l;
        }
        let l = Arc::new(Self::default());
        *entry = Arc::downgrade(&l);
        l
    }

    fn bump(&self, channel: &str) {
        if let Some(tx) = self.channels.lock().get(channel) {
            tx.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    // Only the loop removes the last channel. A concurrent subscriber either joins
    // this loop or sees the empty map under the same lock and starts a fresh one.
    fn finished(&self) -> bool {
        let mut channels = self.channels.lock();
        channels.retain(|_, tx| !tx.is_closed());
        channels.is_empty()
    }
}

async fn listen_loop(config: tokio_postgres::Config, tls: Option<MakeRustlsConnect>, url: String, listeners: Arc<Listeners>, cap: Option<Arc<Cap>>, server: Arc<Server>) {
    use futures::StreamExt;
    let mut deaf = cap.as_ref().map(|c| c.deaf.subscribe());
    loop {
        if listeners.finished() || deaf.as_ref().is_some_and(|d| *d.borrow()) {
            return;
        }
        // The listening connection counts against the cap for as long as it's open.
        let _slot = match cap.clone() {
            Some(cap) => match tokio::task::spawn_blocking({
                let server = server.clone();
                move || cap.slot(Duration::from_secs(30), Some(&server), None, None)
            })
            .await
            {
                Ok(Ok(Place::New(slot, _))) => Some(slot),
                Ok(Ok(Place::Idle(_))) => unreachable!("it takes a new one only"),
                Ok(Err(e)) => {
                    tracing::warn!(db = %url, error = %e, "no connection free to LISTEN on; retrying");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
                Err(_) => return,
            },
            None => None,
        };
        let session = async {
            let (client, mut messages) = match &tls {
                Some(t) => {
                    let (client, mut conn) = config.connect(t.clone()).await?;
                    (client, futures::stream::poll_fn(move |cx| conn.poll_message(cx)).boxed())
                }
                None => {
                    let (client, mut conn) = config.connect(NoTls).await?;
                    (client, futures::stream::poll_fn(move |cx| conn.poll_message(cx)).boxed())
                }
            };
            // The connection only makes progress while its messages are polled.
            let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();
            let (dispatch, says) = (listeners.clone(), server.clone());
            let pump = tokio::spawn(async move {
                while let Some(m) = messages.next().await {
                    match m {
                        Ok(tokio_postgres::AsyncMessage::Notification(n)) => {
                            says.answered();
                            dispatch.bump(n.channel())
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                let _ = done_tx.send(());
            });
            let drive = async {
                let mut listening = std::collections::HashSet::new();
                let told = async {
                    if let Some(d) = &mut deaf
                        && d.wait_for(|d| *d).await.is_ok()
                    {
                        return;
                    }
                    std::future::pending().await
                };
                let mut told = std::pin::pin!(told);
                loop {
                    let added: Vec<_> = listeners.channels.lock().keys().filter(|c| !listening.contains(*c)).cloned().collect();
                    if !added.is_empty() {
                        let sql: String = added.iter().map(|c| format!("LISTEN {};", quote_ident(c))).collect();
                        client.batch_execute(&sql).await?;
                        // Close the gap between the initial read and LISTEN, including reconnects.
                        for channel in added {
                            listeners.bump(&channel);
                            listening.insert(channel);
                        }
                    }
                    tokio::select! {
                        _ = &mut done_rx => return Ok::<bool, tokio_postgres::Error>(false),
                        _ = listeners.added.notified() => {}
                        () = &mut told => return Ok(true),
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {
                            if listeners.finished() {
                                return Ok(true);
                            }
                        }
                    }
                }
            };
            let result = drive.await;
            // Gone before its place is.
            pump.abort();
            let _ = pump.await;
            result
        };
        match session.await {
            Ok(true) => return,
            Ok(false) => tracing::warn!(db = %url, "lost the LISTEN connection; reconnecting"),
            Err(e) => tracing::warn!(db = %url, error = %describe(&e), "LISTEN failed; retrying"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn schema_lock_key(schema: &str) -> i64 {
    fnv1a(fnv1a(FNV_OFFSET, b"roll-code-schema:"), schema.as_bytes()) as i64
}

/// NOTIFY is database-wide. A queue belongs to one schema, including on a server
/// running several installations or test fixtures. Keep the name well under 63 bytes.
fn worker_channel(salt: u64, queue: &str) -> String {
    format!("roll_work_{:016x}", fnv1a(salt, queue.as_bytes()))
}

/// FNV-1a, 64-bit: advisory lock keys, stable across builds and nodes (unlike `Hash`). Hashing
/// in parts gives what hashing them joined would.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

fn fnv1a(seed: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(seed, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3))
}

impl Pool {
    fn pause(&self, broken: bool, drops: u32, conflicts: u32) {
        if broken { self.reconnect_backoff(drops) } else { backoff(conflicts) }
    }

    /// Before re-running after a dropped connection.
    fn reconnect_backoff(&self, attempt: u32) {
        self.inner.server.pause(backoff_before(attempt));
    }
}

/// 50 ms doubling to 2 s.
fn backoff_before(attempt: u32) -> Duration {
    Duration::from_millis((50u64 << attempt.saturating_sub(1).min(6)).min(2000))
}

fn backoff(attempt: u32) {
    // Up to 100 ms, half of it random, so conflicting writers don't retry in step.
    let ms = (1u64 << attempt.min(7)).min(100);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos() as u64).unwrap_or(0);
    std::thread::sleep(Duration::from_micros(ms * 500 + nanos % (ms * 500)));
}

impl PoolInner {
    /// One more call that may wait.
    fn enter(&self) -> Result<crate::away::Call<'_>> {
        if self.login.membership { Ok(crate::away::apart()) } else { self.server.enter() }
    }

    /// Each time the server turns out to be away, whoever is in line for a connection hears of it.
    async fn let_go(pool: std::sync::Weak<PoolInner>, mut away: tokio::sync::watch::Receiver<bool>) {
        while away.wait_for(|a| *a).await.is_ok() {
            let Some(p) = pool.upgrade() else { return };
            // (Whoever saw it there still is in line once this has the lock.)
            drop(p.state.lock());
            p.freed.notify_all();
            drop(p);
            if away.wait_for(|a| !*a).await.is_err() {
                return;
            }
        }
    }

    fn here(&self) -> Result<()> {
        if self.login.membership { Ok(()) } else { self.server.here() }
    }

    /// Whether `c` is set to this pool's schema. It always is: but if it weren't, nothing else would say so, and one product would read
    /// and write another's tables.
    fn owns(&self, c: &PgConn) -> bool {
        let its = Arc::ptr_eq(&c.of.schema, &self.schema);
        if !its {
            tracing::error!(schema = %c.of.schema, pool = %self.schema, "a database connection is in the wrong pool: it's closed");
        }
        its
    }

    fn counts(&self, more: impl FnOnce(&mut Opened)) {
        more(OPENED.lock().entry(self.schema.clone()).or_default());
    }

    /// What a session of this pool is set to.
    fn setup(&self) -> String {
        let timeout = self.opts.statement_timeout.as_millis();
        let setup = format!(
            "SET search_path TO {}; SET statement_timeout = {timeout}; SET idle_in_transaction_session_timeout = {}; SET lock_timeout = {timeout}",
            quote_ident(&self.schema),
            self.opts.silent_within.as_millis()
        );
        // The first session to a server sends this one by itself, as it may be refused; the others with the rest, or not at all.
        if self.server.looks.get() == Some(&true) { format!("{setup}; SET {} = {}", CHECKS.0, LOOKS.as_millis()) } else { setup }
    }

    /// Another pool's idle session becomes this one's, once Postgres has answered that it is. With the wrong schema it wouldn't fail,
    /// but read and write another product's tables: so `None` for anything but the right answer, and the session is closed.
    fn adopt(&self, c: PgConn, generation: u64) -> Option<PgConn> {
        // One round trip, in one transaction: all of it holds, or nothing does. And it has to be that one: in another that somebody left
        // open the answer would be right too, until a ROLLBACK brings the old schema back. (Its beginning isn't this statement's then.)
        let setup = format!("RESET ALL; {}; SET application_name TO '{}'; SELECT pg_catalog.current_schema(), pg_catalog.now() = pg_catalog.statement_timestamp()", self.setup(), application(&self.schema));
        let said = self.server.wait(Some(OPENING), c.client.simple_query(&setup));
        let is_ours = said.as_ref().is_ok_and(|all| {
            let rows: Vec<_> = all.iter().filter_map(|m| if let tokio_postgres::SimpleQueryMessage::Row(r) = m { Some((r.get(0), r.get(1))) } else { None }).collect();
            rows == [(Some(&*self.schema), Some("t"))]
        });
        if !is_ours {
            let error = said.err().map(|e| Error::from(e).to_string());
            tracing::info!(schema = %self.schema, error, "another product's idle database connection couldn't be taken over: it's closed");
            return None;
        }
        Some(c.now_of(self, generation))
    }

    fn open_conn(&self, pooled: bool, generation: u64) -> Result<PgConn> {
        let most = waits_for(self.opts.acquire_timeout);
        let deadline = Instant::now() + most;
        // (The first one of a pool shows that one can log in.)
        let (mut login, mut closed) = (pooled.then_some(&self.login), None);
        let (slot, in_place) = loop {
            let Some(cap) = &self.cap else { break (None, false) };
            let place = cap.slot(deadline.saturating_duration_since(Instant::now()), (!self.login.membership).then_some(&self.server), login, closed);
            match place.map_err(|e| if let Error::PoolTimeout(_) = e { waited_out(&self.schema, most) } else { e })? {
                Place::New(slot, in_place) => break (Some(slot), in_place),
                Place::Idle(c) => {
                    if let Some(c) = self.adopt(*c, generation) {
                        self.counts(|o| o.handed += 1);
                        return Ok(c);
                    }
                    // It's closed. No other is tried: this one logs in, in its place.
                    (login, closed) = (None, Some(Instant::now()));
                }
            }
        };
        let began = Instant::now();
        let (config, tls) = (self.config.clone(), self.tls.clone());
        let looks = self.server.looks.get().copied();
        let setup = if pooled { self.setup() } else { format!("SET statement_timeout = {}", self.opts.statement_timeout.as_millis()) };
        // Postgres refuses a write too, whatever a caller sends through `read`.
        let setup = if self.login.read_only { format!("{setup}; SET default_transaction_read_only = on") } else { setup };
        let (url, server, session) = (self.url.clone(), self.server.clone(), Arc::new(Session::default()));
        let its = session.clone();
        let mut opening = Ends(rt().spawn(async move {
            let client = match tls {
                Some(t) => {
                    let (client, conn) = config.connect(t).await?;
                    tokio::spawn(watch(conn, url, its, slot));
                    client
                }
                None => {
                    let (client, conn) = config.connect(NoTls).await?;
                    tokio::spawn(watch(conn, url, its, slot));
                    client
                }
            };
            if looks.is_some() {
                client.batch_execute(&setup).await?;
            } else {
                let (set, took) = futures::join!(client.batch_execute(&setup), set_each(&client, [CHECKS]));
                set?;
                _ = server.looks.set(took?);
            }
            Ok::<_, tokio_postgres::Error>(client)
        }));
        let client = self.server.wait(Some(OPENING), async { (&mut opening.0).await.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic())) })?;
        self.counts(|o| {
            o.connections += 1;
            o.in_place += u64::from(in_place);
            o.took += began.elapsed();
        });
        let mut c = PgConn::new(client, generation, self, session);
        // (A place of its own between three quarters of the time and five.)
        let part = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 0) % 512;
        c.until = self.cap.as_ref().and_then(|cap| cap.state.lock().close_after).map(|age| c.opened + age * 3 / 4 + age * part as u32 / 1024);
        Ok(c)
    }

    /// This pool's longest-idle connection, for another pool under the same cap: it isn't this one's any more. `None` if it has none
    /// (or is busy: never wait on another pool's lock).
    fn give_idle(&self) -> Option<PgConn> {
        let mut st = self.state.try_lock()?;
        if st.idle.is_empty() {
            return None;
        }
        let c = st.idle.remove(0);
        st.open -= 1;
        // (Another one of that time turned out dead.)
        c.broken.set(c.broken.get() || c.generation < st.generation);
        drop(st);
        self.freed.notify_one();
        Some(c)
    }
}

/// A process's cap on the connections it opens to one Postgres server, shared by every pool and
/// LISTEN connection to it, whichever product opened them: rolld's `ROLL_SYSTEM_DB_CONNECTIONS`.
/// A pool that would go over it gets the connection that has been idle for longest, whichever pool
/// has it ([`PoolInner::adopt`]; one that can't be its own is closed for a new one), or waits for one
/// (up to its `acquire_timeout`).
struct Capacity {
    membership: Option<Arc<Cap>>,
    limit: usize,
    open: usize,
    /// Who waits for a place. Only the first takes one: otherwise it would be chance who does, and one could wait for as long as others
    /// come.
    line: VecDeque<Waits>,
    /// How many ever stood in it.
    tickets: u64,
    /// Connections that came back while somebody had waited for longer than [`PATIENT`]: the first in line's, and in no pool.
    given: Vec<PgConn>,
    /// How many connections came back while somebody waited.
    back: u64,
    /// [`ConnectionLimit::close_after`].
    close_after: Option<Duration>,
    /// Somebody looks for old ones already.
    looks: bool,
}

/// For so long a pool that is asked without a break keeps its connections, whoever waits for one.
const PATIENT: Duration = Duration::from_millis(100);

struct Waits {
    ticket: u64,
    /// Before all that aren't.
    ahead: bool,
    /// From then on what comes back is theirs, whichever pool's it was.
    due: Instant,
}

/// Where in a [`Cap`]'s line somebody begins to wait.
#[derive(Clone, Copy, PartialEq)]
enum Stands {
    Last,
    /// They were first already, and the connection that was closed for them leaves its place.
    Again,
    /// They have a connection that others wait for, and give it back once they got this one too: before all others, and at once.
    HasOne,
}

impl Capacity {
    fn new(limit: usize) -> Capacity {
        Capacity { membership: None, limit: limit.max(1), open: 0, line: VecDeque::new(), tickets: 0, given: Vec::new(), back: 0, close_after: None, looks: false }
    }

    fn is_first(&self, me: &InLine) -> bool {
        self.line.front().is_some_and(|w| w.ticket == me.ticket)
    }

    /// Whether somebody has waited for so long that the next one that comes back is theirs.
    fn is_due(&self) -> bool {
        let now = Instant::now();
        self.line.iter().filter(|w| w.due <= now).count() > self.given.len()
    }
}

/// A place in a [`Cap`]'s line, until it's dropped.
struct InLine<'a> {
    cap: &'a Cap,
    ticket: u64,
}

impl Drop for InLine<'_> {
    fn drop(&mut self) {
        let mut state = self.cap.state.lock();
        state.line.retain(|w| w.ticket != self.ticket);
        // Nobody is there to take them any more. (They close once the lock is free: that gives their places back.)
        let nobodys = if state.line.is_empty() { std::mem::take(&mut state.given) } else { Vec::new() };
        drop(state);
        self.cap.freed.notify_all();
        drop(nobodys);
    }
}

struct Cap {
    state: Mutex<Capacity>,
    freed: Condvar,
    pools: Mutex<Vec<std::sync::Weak<PoolInner>>>,
    /// [`ConnectionLimit::stop_listening`].
    deaf: tokio::sync::watch::Sender<bool>,
}

/// How long a connection that was closed for somebody may take to be gone.
const CLOSES_WITHIN: Duration = Duration::from_millis(100);

/// One connection's place under a [`Cap`]; given back when the connection closes.
struct Slot(Arc<Cap>);

/// What [`Cap::slot`] found.
enum Place {
    /// For a new connection, and whether an idle one was closed for it.
    New(Slot, bool),
    /// Another pool's connection, with its place: nobody's until it's set up for whoever asked.
    Idle(Box<PgConn>),
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.state.lock().open -= 1;
        self.0.freed.notify_all();
    }
}

fn caps() -> &'static Mutex<HashMap<String, Arc<Cap>>> {
    static CAPS: OnceLock<Mutex<HashMap<String, Arc<Cap>>>> = OnceLock::new();
    CAPS.get_or_init(Default::default)
}

/// One server and login: pools whose URLs differ only in options share a cap.
fn server_key(c: &tokio_postgres::Config) -> String {
    format!("{:?}|{:?}|{:?}|{:?}", c.get_hosts(), c.get_ports(), c.get_dbname(), c.get_user())
}

fn cap_for(config: &tokio_postgres::Config) -> Option<Arc<Cap>> {
    caps().lock().get(&server_key(config)).cloned()
}

/// Cap the connections this process opens to the server and database of `url` at `limit`,
/// across every pool (and LISTEN) to it. Takes effect for pools connected after the call.
pub fn limit_connections(url: &str, limit: usize) -> Result<ConnectionLimit> {
    let (config, _) = pg_config(url, None)?;
    let cap = Cap::new(limit);
    caps().lock().insert(server_key(&config), cap.clone());
    Ok(ConnectionLimit(cap))
}

/// Controls the same cap even for pools that are already open.
pub struct ConnectionLimit(Arc<Cap>);

fn read_only_servers() -> &'static Mutex<std::collections::HashSet<String>> {
    static SERVERS: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    SERVERS.get_or_init(Default::default)
}

/// Every pool this process connects to the server and database of `url` from now on is
/// read-only, whichever product opens it ([`crate::Db::connect_read_only`]): a read region's
/// system database is a replica, written only at the home (docs/secrets/multi-region.md).
pub fn read_only_server(url: &str) -> Result<()> {
    let (config, _) = pg_config(url, None)?;
    read_only_servers().lock().insert(server_key(&config));
    Ok(())
}

/// Whether the server at `url` is a standby replaying another's WAL (`pg_is_in_recovery()`): a
/// read region's replica must be one, or what it serves isn't the home's.
pub fn in_recovery(url: &str) -> Result<bool> {
    let (config, tls) = pg_config(url, None)?;
    Ok(run(async move {
        let client = match tls {
            Some(t) => {
                let (client, conn) = config.connect(t).await?;
                tokio::spawn(conn);
                client
            }
            None => {
                let (client, conn) = config.connect(NoTls).await?;
                tokio::spawn(conn);
                client
            }
        };
        let row = client.query_one("SELECT pg_is_in_recovery()", &[]).await?;
        Ok::<bool, tokio_postgres::Error>(row.get(0))
    })?)
}

pub(crate) fn is_read_only_server(url: &str) -> bool {
    let servers = read_only_servers().lock();
    !servers.is_empty() && pg_config(url, None).is_ok_and(|(config, _)| servers.contains(&server_key(&config)))
}

impl ConnectionLimit {
    /// Close connections about so long after they were opened (a day at most), once nobody uses them: what Postgres keeps for a session
    /// grows with every table it has seen and every statement it has prepared. Not all at once: each between three quarters of this time
    /// and five. `None`: never.
    pub fn close_after(&self, age: Option<Duration>) {
        let first = {
            let mut state = self.0.state.lock();
            state.close_after = age.map(|a| a.min(Duration::from_secs(86_400)));
            age.is_some() && !std::mem::replace(&mut state.looks, true)
        };
        if first {
            let cap = Arc::downgrade(&self.0);
            let looks = std::thread::Builder::new().name("code-sql-old".into()).spawn(move || loop {
                let Some(cap) = cap.upgrade() else { return };
                cap.close_old();
                drop(cap);
                std::thread::sleep(Duration::from_millis(500));
            });
            if let Err(e) = looks {
                tracing::warn!(error = %e, "old idle database connections stay open until they're used again");
            }
        }
    }

    /// End this process' LISTEN session, for good: its [`crate::Worker`]s look by themselves from now on. For one that takes no new work.
    pub fn stop_listening(&self) {
        self.0.deaf.send_replace(true);
    }

    /// Stop new opens above the new limit immediately. Wait for excess leases to
    /// return and their sockets to close before another process can use the space.
    pub fn resize(&self, limit: usize) {
        let cap = &self.0;
        let mut state = cap.state.lock();
        state.limit = limit.saturating_sub(usize::from(state.membership.is_some())).max(1);
        cap.trim(state);
    }
}

impl Cap {
    fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self { state: Mutex::new(Capacity::new(limit)), freed: Condvar::new(), pools: Mutex::new(Vec::new()), deaf: tokio::sync::watch::channel(false).0 })
    }

    // Only the Postgres membership backend takes this slot. Register before
    // opening the first client, while the other pools may already have idles.
    fn membership(&self) -> Result<Arc<Self>> {
        let mut state = self.state.lock();
        if let Some(cap) = &state.membership {
            return Ok(cap.clone());
        }
        if state.limit < 3 {
            return Err(Error::Other("need three connections for cluster membership, LISTEN and SQL".into()));
        }
        let cap = Self::new(1);
        state.membership = Some(cap.clone());
        state.limit -= 1;
        self.trim(state);
        Ok(cap)
    }

    fn trim<'a>(&'a self, mut state: parking_lot::MutexGuard<'a, Capacity>) {
        self.freed.notify_all();
        while state.open > state.limit {
            drop(state);
            drop(self.longest_idle());
            state = self.state.lock();
            if state.open > state.limit {
                self.freed.wait_for(&mut state, Duration::from_millis(20));
            }
        }
    }

    /// Taken from its pool. Whoever drops it closes it.
    fn longest_idle(&self) -> Option<PgConn> {
        let pools: Vec<Arc<PoolInner>> = {
            let mut pools = self.pools.lock();
            pools.retain(|p| p.strong_count() > 0);
            pools.iter().filter_map(std::sync::Weak::upgrade).collect()
        };
        // The one that has been idle for longest, whichever pool has it: a pool that's asked all the time keeps its own.
        let oldest = pools.iter().filter_map(|p| Some((p.state.try_lock()?.idle.first()?.idle_since.get(), p))).min_by_key(|(since, _)| *since);
        oldest.and_then(|(_, p)| p.give_idle())
    }

    /// Close what is idle and old.
    fn close_old(&self) {
        let pools: Vec<Arc<PoolInner>> = self.pools.lock().iter().filter_map(std::sync::Weak::upgrade).collect();
        for p in pools {
            // (One that's busy has its turn the next time.)
            let Some(mut st) = p.state.try_lock() else { continue };
            let old: Vec<PgConn> = st.idle.extract_if(.., |c| c.is_old()).collect();
            st.open -= old.len();
            drop(st);
            for c in old {
                ENDED[1].fetch_add(1, Ordering::Relaxed);
                drop(c);
                p.freed.notify_one();
            }
        }
    }

    fn stand(&self, how: Stands) -> InLine<'_> {
        let mut state = self.state.lock();
        state.tickets += 1;
        let (ticket, ahead) = (state.tickets, how != Stands::Last);
        let at = if ahead { state.line.iter().take_while(|w| w.ahead).count() } else { state.line.len() };
        let due = Instant::now() + if how == Stands::HasOne { Duration::ZERO } else { PATIENT };
        state.line.insert(at, Waits { ticket, ahead, due });
        InLine { cap: self, ticket }
    }

    /// `server`: it isn't waited for while that is away. `login`: whoever asks can also use a connection that logged in so. `closed`: when
    /// one was closed for them already.
    fn slot(self: &Arc<Self>, timeout: Duration, server: Option<&Arc<Server>>, login: Option<&Arc<Login>>, mut closed: Option<Instant>) -> Result<Place> {
        let deadline = Instant::now() + timeout;
        let mut wonders: Option<Wonders> = server.map(|s| s.wonders());
        let me = self.stand(match closed {
            Some(_) => Stands::Again,
            None if HAS.with_borrow(|has| !has.is_empty()) => Stands::HasOne,
            None => Stands::Last,
        });
        loop {
            if let (Some(s), Some(w)) = (server, &mut wonders) {
                s.here()?;
                s.wonder(w);
            }
            // It takes a moment until the socket of one that was closed for them is gone: no second one is closed for the same caller
            // meanwhile, and what comes back is left to the next.
            let closes = closed.is_some_and(|at| at.elapsed() <= CLOSES_WITHIN);
            let (first, too_many, given, back) = {
                let mut state = self.state.lock();
                let first = state.is_first(&me);
                let given = if first && !closes { state.given.pop() } else { None };
                if first && given.is_none() && state.open < state.limit {
                    state.open += 1;
                    return Ok(Place::New(Slot(self.clone()), closed.is_some()));
                }
                (first, state.open > state.limit, given, state.back)
            };
            // Full: take another pool's idle connection, or close it. No lock held: closing one gives its
            // slot back, and a pool dropped here closes all of its own.
            if first && !closes {
                match given.or_else(|| self.longest_idle()) {
                    Some(c) if !too_many && login.is_some_and(|l| c.may_go_to(l)) => return Ok(Place::Idle(Box::new(c))),
                    other => closed = other.is_some().then(Instant::now),
                }
            }
            let mut state = self.state.lock();
            if state.is_first(&me) && (!first || state.open < state.limit || !closes && (state.back != back || !state.given.is_empty())) {
                continue;
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(Error::PoolTimeout(timeout));
            }
            // Woken when a slot frees, a connection comes back or somebody leaves the line; and look again now and then.
            let retry = if closed.is_some() { Duration::from_millis(5) } else { LOOK_UP };
            self.freed.wait_until(&mut state, deadline.min(now + retry));
        }
    }
}

// Dropping the Client only queues a disconnect. Keep its slot until the driver
// actually closes the socket, including on setup failure and during a handoff.
async fn watch<F: Future<Output = Result<(), tokio_postgres::Error>>>(conn: F, url: String, session: Arc<Session>, _slot: Option<Slot>) {
    // (Its client hears that it's closed once `conn` is dropped: after this.)
    let mut conn = std::pin::pin!(conn);
    if let Err(e) = conn.as_mut().await {
        session.cut.store(e.code() == Some(&SqlState::IDLE_IN_TRANSACTION_SESSION_TIMEOUT), Ordering::SeqCst);
        if session.idle.load(Ordering::SeqCst) {
            // The next call opens another. (That the server is gone is said elsewhere.)
            ENDED[0].fetch_add(1, Ordering::Relaxed);
            tracing::debug!(db = %url, error = %describe(&e), "an idle database connection was ended");
        } else {
            tracing::warn!(db = %url, error = %describe(&e), "database connection lost");
        }
    }
}

/// What a session's own task and whoever has it tell each other.
#[derive(Default)]
struct Session {
    /// Postgres ended it because the write that had it was silent for too long ([`PgOptions::silent_within`]).
    cut: AtomicBool,
    /// Nobody has it: if it ends now, no call notices.
    idle: AtomicBool,
}

static ENDED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Idle connections that ended since the process began.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ended {
    /// Not by this process: the server, or something between.
    pub by_others: u64,
    /// As they were old ([`ConnectionLimit::close_after`]).
    pub old: u64,
}

pub fn ended_so_far() -> Ended {
    Ended { by_others: ENDED[0].load(Ordering::Relaxed), old: ENDED[1].load(Ordering::Relaxed) }
}

struct Lease<'a> {
    pool: &'a PoolInner,
    conn: Option<PgConn>,
    _turn: Option<tokio::sync::OwnedSemaphorePermit>,
}

thread_local! {
    /// The schemas whose connections this thread has: more than one if it asks for another in the middle of a call.
    static HAS: RefCell<Vec<Arc<str>>> = const { RefCell::new(Vec::new()) };
}

/// Those who ask the database one after the other, however many they are ([`in_turn`]).
#[derive(Clone)]
pub struct Turns {
    one: Arc<tokio::sync::Semaphore>,
    /// Nanoseconds waited for it, all together.
    waited: Arc<AtomicU64>,
}

impl Default for Turns {
    fn default() -> Turns {
        Turns { one: Arc::new(tokio::sync::Semaphore::new(1)), waited: Arc::default() }
    }
}

impl Turns {
    /// The same turns, with what's waited for them counted in `waited`.
    pub fn counted(&self, waited: &Arc<AtomicU64>) -> Turns {
        Turns { one: self.one.clone(), waited: waited.clone() }
    }
}

thread_local!(static TURNS: RefCell<Option<Turns>> = const { RefCell::new(None) });

/// `f`, in which every call to Postgres waits until none of the others in `turns` has a connection, in the order they came. (One after
/// another for each call, not for all of `f`; SQLite has readers of its own.)
pub async fn in_turn<F: Future>(turns: &Turns, f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    std::future::poll_fn(|cx| {
        // (Whoever takes the same turns already goes on counting its waits.)
        let same = TURNS.with_borrow(|t| t.clone().filter(|t| Arc::ptr_eq(&t.one, &turns.one)));
        same.as_ref().unwrap_or(turns).with(|| f.as_mut().poll(cx))
    })
    .await
}

impl Turns {
    /// [`in_turn`] for what runs on this thread.
    pub fn with<T>(&self, f: impl FnOnce() -> T) -> T {
        Turns::set(Some(self.clone()), f)
    }

    /// What others wait for too, in the middle of `f` of [`Turns::with`]: it takes no turn.
    pub fn aside<T>(f: impl FnOnce() -> T) -> T {
        Turns::set(None, f)
    }

    fn set<T>(turns: Option<Turns>, f: impl FnOnce() -> T) -> T {
        struct Before(Option<Turns>);
        impl Drop for Before {
            fn drop(&mut self) {
                TURNS.set(self.0.take());
            }
        }
        let _before = Before(TURNS.replace(turns));
        f()
    }
}

/// This thread's turn, if it takes turns and hasn't a connection already.
fn turn(within: Duration) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
    let Some(Turns { one: turns, waited }) = TURNS.with_borrow(Clone::clone).filter(|_| HAS.with_borrow(Vec::is_empty)) else { return Ok(None) };
    if let Ok(turn) = turns.clone().try_acquire_owned() {
        return Ok(Some(turn));
    }
    let began = Instant::now();
    let turn = run(async move { tokio::time::timeout(within, turns.acquire_owned()).await });
    waited.fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
    match turn {
        Ok(turn) => Ok(turn.ok()),
        Err(_) => Err(Error::PoolTimeout(within)),
    }
}

/// Whoever has a connection and waits longer than this for another is told of.
const LONG: Duration = Duration::from_secs(5);

impl<'a> Lease<'a> {
    fn new(pool: &'a PoolInner, conn: PgConn, turn: Option<tokio::sync::OwnedSemaphorePermit>) -> Lease<'a> {
        HAS.with_borrow_mut(|has| has.push(pool.schema.clone()));
        conn.session.idle.store(false, Ordering::SeqCst);
        Lease { pool, conn: Some(conn), _turn: turn }
    }
}

impl Lease<'_> {
    fn conn(&self) -> &PgConn {
        self.conn.as_ref().expect("leased")
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        HAS.with_borrow_mut(|has| has.pop());
        let Some(c) = self.conn.take() else { return };
        // Claims held for a write: given back before anyone else gets the connection. A
        // connection that can't is closed, which gives them back too.
        let held = std::mem::take(&mut *c.held.borrow_mut());
        if !held.is_empty() && !c.broken.get() && !c.in_tx.get() {
            let unlock: String = held.iter().map(|k| format!("SELECT pg_advisory_unlock({k});")).collect();
            if c.wait(c.client.batch_execute(&unlock)).is_err() {
                c.broken.set(true);
            }
        }
        let mut st = self.pool.state.lock();
        // A connection still in a transaction (a panic in the closure) is dropped: the server
        // rolls it back.
        if c.broken.get() || c.client.is_closed() {
            st.open -= 1;
            st.generation = st.generation.max(c.generation + 1);
        } else if c.in_tx.get() || !self.pool.owns(&c) || self.pool.cap.as_ref().is_some_and(|cap| {
            let state = cap.state.lock();
            state.open > state.limit
        }) {
            st.open -= 1;
        } else if c.is_old() {
            st.open -= 1;
            ENDED[1].fetch_add(1, Ordering::Relaxed);
        } else {
            c.session.idle.store(true, Ordering::SeqCst);
            c.idle_since.set(Instant::now());
            c.broken.set(c.generation < st.generation);
            // (Never the other way round: a pool's lock is taken before the cap's.)
            let due = self.pool.cap.as_ref().map(|cap| cap.state.lock()).filter(|state| state.is_due());
            match due {
                Some(mut state) => {
                    st.open -= 1;
                    state.given.push(c);
                }
                None => st.idle.push(c),
            }
        }
        drop(st);
        self.pool.freed.notify_one();
        // Another pool under the same cap may be waiting for it.
        if let Some(cap) = &self.pool.cap {
            cap.state.lock().back += 1;
            cap.freed.notify_all();
        }
    }
}

/// What follows from the schema a session is set to. It's one value, so that nothing of another schema stays behind.
struct Of {
    schema: Arc<str>,
    /// What [`PgConn::claim`] hashes keys with: the schema's, so two schemas' claims (or a claim
    /// and a schema's migration lock) never meet.
    salt: u64,
    worker_salt: u64,
}

impl Of {
    fn new(schema: Arc<str>) -> Of {
        Of { salt: fnv1a(fnv1a(fnv1a(FNV_OFFSET, b"roll-code-claim:"), schema.as_bytes()), b"\0"), worker_salt: schema_lock_key(&schema) as u64, schema }
    }
}

/// The statements a connection has prepared, at most [`STATEMENTS`] in all. The same text is another one in each schema: it's about
/// other tables.
#[derive(Default)]
struct Prepared(Vec<(Arc<str>, HashMap<String, Statement>)>);

impl Prepared {
    fn get(&self, schema: &str, sql: &str) -> Option<&Statement> {
        self.0.iter().find(|(s, _)| **s == *schema)?.1.get(sql)
    }

    /// `schema`'s, which are the last ones to be forgotten from now on.
    fn of(&mut self, schema: &Arc<str>) -> &mut HashMap<String, Statement> {
        let at = self.0.iter().position(|(s, _)| s == schema);
        let its = at.map_or_else(|| (schema.clone(), HashMap::new()), |i| self.0.remove(i));
        self.0.push(its);
        &mut self.0.last_mut().expect("just put there").1
    }

    fn put(&mut self, schema: &Arc<str>, sql: &str, st: Statement) {
        self.of(schema);
        while self.0.len() > 1 && self.0.iter().map(|(_, m)| m.len()).sum::<usize>() >= STATEMENTS {
            self.0.remove(0);
        }
        let its = self.of(schema);
        if its.len() >= STATEMENTS {
            its.clear();
        }
        its.insert(sql.to_string(), st);
    }
}

pub(crate) struct PgConn {
    client: Client,
    login: Arc<Login>,
    server: Arc<Server>,
    /// Longest one statement is waited for.
    most: Duration,
    /// The pool's generation when this was opened, or came to it.
    generation: u64,
    opened: Instant,
    of: Of,
    statements: RefCell<Prepared>,
    /// The connection is unusable (closed, or its state unknown).
    broken: Cell<bool>,
    session: Arc<Session>,
    /// From then on it's closed once nobody has it.
    until: Option<Instant>,
    /// A serialization failure or deadlock: the transaction can be re-run.
    conflict: Cell<bool>,
    in_tx: Cell<bool>,
    idle_since: Cell<Instant>,
    /// The first statement that failed in the current transaction.
    failed: RefCell<Option<Error>>,
    /// The current write is read committed (claims lock at once).
    read_committed: Cell<bool>,
    /// Keys the current serializable attempt claimed.
    claims: RefCell<Vec<i64>>,
    pub(crate) wakes: crate::Wakes,
    /// Session advisory locks this write holds (taken before its BEGIN).
    held: RefCell<Vec<i64>>,
}

impl PgConn {
    fn new(client: Client, generation: u64, pool: &PoolInner, session: Arc<Session>) -> PgConn {
        PgConn {
            client,
            login: pool.login.clone(),
            server: pool.server.clone(),
            most: pool.opts.statement_timeout + pool.opts.patience.beyond,
            generation,
            opened: Instant::now(),
            of: Of::new(pool.schema.clone()),
            statements: Default::default(),
            broken: Cell::new(false),
            session,
            until: None,
            conflict: Cell::new(false),
            in_tx: Cell::new(false),
            idle_since: Cell::new(Instant::now()),
            failed: RefCell::new(None),
            read_committed: Cell::new(false),
            claims: RefCell::new(Vec::new()),
            wakes: RefCell::new(Vec::new()),
            held: RefCell::new(Vec::new()),
        }
    }

    fn is_old(&self) -> bool {
        self.until.is_some_and(|until| Instant::now() >= until)
    }

    /// Whether a pool with this login can have it: nothing of whoever had it last is still going on.
    fn may_go_to(&self, login: &Arc<Login>) -> bool {
        *self.login == *login.as_ref()
            && !login.membership
            && !login.read_only
            && self.opened.elapsed() < login.hands_on_for
            && !self.broken.get()
            && !self.in_tx.get()
            && self.held.borrow().is_empty()
            && !self.client.is_closed()
    }

    /// The same session, as a new one of `pool`'s but for its age and what it has prepared.
    fn now_of(self, pool: &PoolInner, generation: u64) -> PgConn {
        self.statements.borrow_mut().of(&pool.schema);
        PgConn { opened: self.opened, until: self.until, statements: self.statements, ..PgConn::new(self.client, generation, pool, self.session) }
    }

    /// Wait on this thread for what the client asked.
    fn wait<T>(&self, f: impl Future<Output = std::result::Result<T, tokio_postgres::Error>>) -> std::result::Result<T, Failed> {
        self.server.wait(Some(self.most), f)
    }

    /// The same for many statements at once, of which each may take its time.
    fn wait_for_all<T>(&self, f: impl Future<Output = std::result::Result<T, tokio_postgres::Error>>) -> std::result::Result<T, Failed> {
        self.server.wait(None, f)
    }

    /// `Conn::claim`: a read-committed write takes the key's lock now; a serializable one notes
    /// it, and if it loses a conflict its next attempt holds the lock from before its BEGIN.
    pub(crate) fn claim(&self, key: &str) -> Result<()> {
        let k = fnv1a(self.of.salt, key.as_bytes()) as i64;
        if self.held.borrow().contains(&k) {
            return Ok(());
        }
        if self.read_committed.get() {
            return self.batch(&format!("SELECT pg_advisory_xact_lock({k})"));
        }
        self.claims.borrow_mut().push(k);
        Ok(())
    }

    // Send the hints in the commit round trip. Postgres delivers them only on commit.
    fn commit(&self) -> std::result::Result<(), Failed> {
        let wakes = self.wakes.borrow();
        if wakes.is_empty() {
            return self.wait(self.client.batch_execute("COMMIT"));
        }
        let mut batch: String = wakes.iter().map(|c| format!("NOTIFY {};", worker_channel(self.of.worker_salt, c))).collect();
        batch.push_str("COMMIT");
        self.wait(self.client.batch_execute(&batch))
    }

    fn reset_flags(&self) {
        self.wakes.borrow_mut().clear();
        self.conflict.set(false);
        *self.failed.borrow_mut() = None;
    }

    /// Classify an error: remember whether the transaction can be re-run.
    fn note(&self, e: Failed) -> Error {
        self.note_of(e, None)
    }

    /// The same of a statement and how many bytes went with it.
    fn note_of(&self, e: Failed, asked: Option<(&str, usize)>) -> Error {
        match e.code() {
            Some("40001" | "40P01") => self.conflict.set(true),
            // A cached plan went stale after a schema change (another node migrating), or a
            // statement vanished: forget them all and re-run the transaction.
            Some("0A000" | "26000") => {
                self.statements.take();
                self.conflict.set(true);
            }
            _ => {}
        }
        // (Whoever isn't waited for may still answer: nobody else is to hear that.)
        if self.client.is_closed() || match &e { Failed::Said(e) => e.is_closed() || ends_session(e), Failed::Away | Failed::Late(_) => true } {
            self.broken.set(true);
        }
        let why = asked.and_then(|(sql, sent)| unfit(&e, sql, sent));
        let err = why.map_or_else(|| Error::from(e), Error::Unfit);
        if self.in_tx.get() {
            let mut failed = self.failed.borrow_mut();
            if failed.is_none() {
                *failed = Some(err.again());
            }
        }
        err
    }

    fn statement(&self, sql: &str) -> Result<Statement> {
        if let Some(s) = self.statements.borrow().get(&self.of.schema, sql) {
            return Ok(s.clone());
        }
        let translated = translate::pg_sql(sql)?;
        let st = self.wait(self.client.prepare(&translated)).map_err(|e| self.note(e))?;
        self.statements.borrow_mut().put(&self.of.schema, sql, st.clone());
        Ok(st)
    }

    /// Run `op` with the statement; once more after a stale cached plan.
    fn with_statement<T>(&self, sql: &str, sent: usize, mut op: impl FnMut(&Statement) -> std::result::Result<T, Failed>) -> Result<T> {
        let mut retried = false;
        loop {
            let st = self.statement(sql)?;
            match op(&st) {
                Ok(v) => return Ok(v),
                Err(e) => {
                    let stale = matches!(e.code(), Some("0A000" | "26000"));
                    if stale && !retried && !self.in_tx.get() {
                        self.statements.take();
                        retried = true;
                        continue;
                    }
                    return Err(self.note_of(e, Some((sql, sent))));
                }
            }
        }
    }

    pub(crate) fn execute(&self, sql: &str, values: &[ValueRef<'_>]) -> Result<u64> {
        let params: Vec<Param<'_>> = values.iter().map(|v| Param(*v)).collect();
        let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
        self.with_statement(sql, sent(values), |st| self.wait(self.client.execute(st, &refs)))
    }

    pub(crate) fn execute_many(&self, sql: &str, rows: &[Vec<ValueRef<'_>>]) -> Result<u64> {
        let mut total = 0;
        for chunk in rows.chunks(PIPELINE) {
            let params: Vec<Vec<Param<'_>>> = chunk.iter().map(|r| r.iter().map(|v| Param(*v)).collect()).collect();
            let refs: Vec<Vec<&(dyn ToSql + Sync)>> = params.iter().map(|r| r.iter().map(|p| p as &(dyn ToSql + Sync)).collect()).collect();
            let most = chunk.iter().map(|r| sent(r)).max().unwrap_or(0);
            total += self.with_statement(sql, most, |st| {
                let futs = refs.iter().map(|r| self.client.execute(st, r));
                self.wait_for_all(futures::future::try_join_all(futs)).map(|n| n.iter().sum::<u64>())
            })?;
        }
        Ok(total)
    }

    pub(crate) fn execute_pipeline(&self, steps: &[(&str, Vec<Vec<ValueRef<'_>>>)]) -> Result<Vec<u64>> {
        // Prepared one by one (cached after a connection's first time), then sent together.
        let stmts: Vec<Option<Statement>> =
            steps.iter().map(|(sql, rows)| if rows.is_empty() { Ok(None) } else { self.statement(sql).map(Some) }).collect::<Result<_>>()?;
        let calls: Vec<(usize, Vec<Param<'_>>)> =
            steps.iter().enumerate().flat_map(|(i, (_, rows))| rows.iter().map(move |r| (i, r.iter().map(|v| Param(*v)).collect()))).collect();
        let mut counts = vec![0u64; steps.len()];
        for chunk in calls.chunks(PIPELINE) {
            let refs: Vec<Vec<&(dyn ToSql + Sync)>> = chunk.iter().map(|(_, p)| p.iter().map(|p| p as &(dyn ToSql + Sync)).collect()).collect();
            let futs = chunk.iter().zip(&refs).map(|((i, _), r)| self.client.execute(stmts[*i].as_ref().expect("prepared"), r));
            let n = self.wait_for_all(futures::future::try_join_all(futs)).map_err(|e| {
                // (Which of them it was isn't said: the one with the longest row, for a name.)
                let longest = steps.iter().map(|(sql, rows)| (*sql, rows.iter().map(|r| sent(r)).max().unwrap_or(0))).max_by_key(|s| s.1);
                self.note_of(e, longest)
            })?;
            for ((i, _), n) in chunk.iter().zip(n) {
                counts[*i] += n;
            }
        }
        Ok(counts)
    }

    pub(crate) fn query(&self, sql: &str, values: &[ValueRef<'_>]) -> Result<Vec<tokio_postgres::Row>> {
        let params: Vec<Param<'_>> = values.iter().map(|v| Param(*v)).collect();
        let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
        self.with_statement(sql, sent(values), |st| self.wait(self.client.query(st, &refs)))
    }

    pub(crate) fn batch(&self, sql: &str) -> Result<()> {
        self.wait(self.client.batch_execute(sql)).map_err(|e| self.note(e))
    }
}

/// Errors after which the session is gone even if the client hasn't noticed yet: connection
/// exceptions (08…), the server shutting down or terminating the backend (57P…), and anything
/// FATAL or PANIC.
fn ends_session(e: &tokio_postgres::Error) -> bool {
    match e.as_db_error() {
        Some(db) => {
            let code = db.code().code();
            code.starts_with("08") || code.starts_with("57P") || matches!(db.severity(), "FATAL" | "PANIC")
        }
        None => false,
    }
}

/// A parameter, encoded for whatever type Postgres inferred for it.
#[derive(Debug)]
struct Param<'a>(ValueRef<'a>);

fn is_text(t: &Type) -> bool {
    matches!(*t, Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN)
}

type BoxError = Box<dyn std::error::Error + Sync + Send>;

/// What [`Error::Unfit`] says of text with a NUL in it, and of text that is too long for an index: with what is beside it there it
/// may take up to 2,704 bytes, after packing.
const NUL: &str = "text can't contain NUL (\\u0000) characters";
const TOO_LONG: &str = "a name or an id in this is too long: use at most 2,000 bytes (if nothing you sent is that long, it's a fault of roll's)";
/// So much text at least was sent with a statement if what's too long for an index came with it.
const FILLS_AN_INDEX: usize = 2_500;

#[derive(Debug, thiserror::Error)]
#[error("{NUL}")]
struct HasNul;

/// The bytes that go with a statement's values.
fn sent(values: &[ValueRef<'_>]) -> usize {
    values.iter().map(|v| match v {
        ValueRef::Text(s) => s.len(),
        ValueRef::Blob(b) => b.len(),
        _ => 0,
    }).sum()
}

/// Why, if `sql` was refused for a value that the database can't hold, of the `sent` bytes that came with it. As a rule a caller sent
/// it, and hears so. Not what the database made itself: a calculation's answer, what is stored already, an index's entry that is
/// longer than all that was sent. Those stay errors.
///
/// What roll made before it sent it (a key joined of several, a list) looks the same as a caller's here, and nobody would see that any
/// more: so each statement says it once, with the index and how much was sent, and never a value.
fn unfit(e: &Failed, sql: &str, sent: usize) -> Option<&'static str> {
    let Failed::Said(e) = e else { return None };
    let (why, index) = if std::error::Error::source(e).is_some_and(|c| c.is::<HasNul>()) {
        (NUL, None)
    } else {
        let db = e.as_db_error()?;
        let long = *db.code() == SqlState::PROGRAM_LIMIT_EXCEEDED && db.message().starts_with("index row");
        if !long || sent < FILLS_AN_INDEX {
            return None;
        }
        (TOO_LONG, db.constraint())
    };
    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let name = named(sql);
    let mut said = SAID.lock();
    if said.len() < 1000 && said.insert(format!("{name} {}", index.unwrap_or_default())) {
        tracing::warn!(statement = %name, index, sent, why, "the database can't hold a value: a caller's as a rule, and if not, roll's own mistake (said once for each statement)");
    }
    Some(why)
}

/// The beginning of a statement, up to where values may be: what it does, and to which table.
fn named(sql: &str) -> String {
    let words = sql.split_whitespace().take_while(|w| !["WHERE", "VALUES", "SET"].contains(&w.to_ascii_uppercase().as_str()));
    let mut name = String::new();
    for w in words {
        if name.len() + w.len() > 200 {
            name.push('…');
            break;
        }
        name.push_str(if name.is_empty() { "" } else { " " });
        name.push_str(w);
    }
    name
}

fn put_text(s: &str, out: &mut BytesMut) -> std::result::Result<IsNull, BoxError> {
    if s.contains('\0') {
        return Err(HasNul.into());
    }
    out.put_slice(s.as_bytes());
    Ok(IsNull::No)
}

impl ToSql for Param<'_> {
    fn to_sql(&self, ty: &Type, out: &mut BytesMut) -> std::result::Result<IsNull, BoxError> {
        match (self.0, ty) {
            (ValueRef::Null, _) => Ok(IsNull::Yes),
            (ValueRef::Int(i), &Type::INT8) => i.to_sql(ty, out),
            (ValueRef::Int(i), &Type::INT4) => i32::try_from(i)?.to_sql(ty, out),
            (ValueRef::Int(i), &Type::INT2) => i16::try_from(i)?.to_sql(ty, out),
            (ValueRef::Int(i), &Type::OID) => u32::try_from(i)?.to_sql(ty, out),
            (ValueRef::Int(i), &Type::BOOL) => (i != 0).to_sql(ty, out),
            (ValueRef::Int(i), &Type::FLOAT8) => (i as f64).to_sql(ty, out),
            (ValueRef::Int(i), &Type::FLOAT4) => (i as f32).to_sql(ty, out),
            (ValueRef::Int(i), &Type::NUMERIC) => {
                numeric_from_i64(i, out);
                Ok(IsNull::No)
            }
            (ValueRef::Int(i), t) if is_text(t) => put_text(&i.to_string(), out),
            (ValueRef::Real(r), &Type::FLOAT8) => r.to_sql(ty, out),
            (ValueRef::Real(r), &Type::FLOAT4) => (r as f32).to_sql(ty, out),
            (ValueRef::Real(r), t) if is_text(t) => put_text(&r.to_string(), out),
            (ValueRef::Text(s), t) if is_text(t) || *t == Type::JSON => put_text(s, out),
            (ValueRef::Text(s), &Type::JSONB) => {
                out.put_u8(1);
                put_text(s, out)
            }
            (ValueRef::Text(s), &Type::BYTEA) => {
                out.put_slice(s.as_bytes());
                Ok(IsNull::No)
            }
            (ValueRef::Blob(b), &Type::BYTEA) => {
                out.put_slice(b);
                Ok(IsNull::No)
            }
            (ValueRef::Blob(b), t) if is_text(t) => put_text(std::str::from_utf8(b)?, out),
            (v, t) => Err(format!("can't bind {v:?} as {t}").into()),
        }
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    to_sql_checked!();
}

/// Any column, decoded into the common model.
struct Any<'a>(ValueRef<'a>);

impl<'a> FromSql<'a> for Any<'a> {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> std::result::Result<Self, BoxError> {
        Ok(Any(match *ty {
            Type::BOOL => ValueRef::Int(bool::from_sql(ty, raw)? as i64),
            Type::INT2 => ValueRef::Int(i16::from_sql(ty, raw)? as i64),
            Type::INT4 => ValueRef::Int(i32::from_sql(ty, raw)? as i64),
            Type::INT8 => ValueRef::Int(i64::from_sql(ty, raw)?),
            Type::OID => ValueRef::Int(u32::from_sql(ty, raw)? as i64),
            Type::FLOAT4 => ValueRef::Real(f32::from_sql(ty, raw)? as f64),
            Type::FLOAT8 => ValueRef::Real(f64::from_sql(ty, raw)?),
            Type::NUMERIC => numeric(raw)?,
            Type::BYTEA => ValueRef::Blob(raw),
            Type::JSONB => ValueRef::Text(std::str::from_utf8(raw.get(1..).unwrap_or_default())?),
            ref t if is_text(t) || *t == Type::JSON => ValueRef::Text(std::str::from_utf8(raw)?),
            ref t => return Err(format!("unsupported column type {t}").into()),
        }))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

pub(crate) fn column<T>(r: &tokio_postgres::Row, i: usize, f: impl FnOnce(ValueRef<'_>) -> Result<T>) -> Result<T> {
    if i >= r.len() {
        return Err(Error::Conversion(format!("no column {i} (the row has {})", r.len())));
    }
    let v: Option<Any<'_>> = r.try_get(i).map_err(|e| Error::Conversion(describe(&e)))?;
    f(v.map(|a| a.0).unwrap_or(ValueRef::Null))
}

/// Decode a binary NUMERIC: an integer when it has no fraction and fits, else a real.
fn numeric(raw: &[u8]) -> std::result::Result<ValueRef<'static>, BoxError> {
    let word = |i: usize| -> std::result::Result<i16, BoxError> {
        raw.get(i..i + 2).map(|b| i16::from_be_bytes([b[0], b[1]])).ok_or_else(|| "truncated NUMERIC".into())
    };
    let (ndigits, weight, sign, dscale) = (word(0)? as usize, word(2)? as i32, word(4)? as u16, word(6)?);
    if sign == 0xC000 {
        return Ok(ValueRef::Real(f64::NAN));
    }
    let digits: Vec<i64> = (0..ndigits).map(|k| word(8 + 2 * k).map(|d| d as i64)).collect::<std::result::Result<_, _>>()?;
    let neg = sign == 0x4000;
    let integral = digits.iter().enumerate().all(|(k, d)| weight - (k as i32) >= 0 || *d == 0);
    if dscale == 0 && integral && weight < 5 {
        let mut v: i128 = 0;
        for k in 0..=weight.max(-1) {
            v = v * 10_000 + digits.get(k as usize).copied().unwrap_or(0) as i128;
        }
        let v = if neg { -v } else { v };
        if let Ok(i) = i64::try_from(v) {
            return Ok(ValueRef::Int(i));
        }
    }
    let mut f = 0f64;
    for (k, d) in digits.iter().enumerate() {
        f += *d as f64 * 10_000f64.powi(weight - k as i32);
    }
    Ok(ValueRef::Real(if neg { -f } else { f }))
}

fn numeric_from_i64(i: i64, out: &mut BytesMut) {
    let mut n = i.unsigned_abs();
    let mut digits = Vec::new();
    while n > 0 {
        digits.push((n % 10_000) as i16);
        n /= 10_000;
    }
    digits.reverse();
    out.put_i16(digits.len() as i16);
    out.put_i16(digits.len().saturating_sub(1) as i16);
    out.put_u16(if i < 0 { 0x4000 } else { 0 });
    out.put_i16(0);
    for d in digits {
        out.put_i16(d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_has_so_long_as_a_whole() {
        let after = |s| within_start(Duration::from_secs(s), Duration::from_secs(30)).as_secs();
        assert_eq!([after(0), after(100), after(119), after(149), after(400)], [150, 50, 31, 30, 30]);
    }

    #[test]
    fn numerics_round_trip() {
        for i in [0i64, 1, -1, 9999, 10_000, 123_456_789, -987_654_321_000, i64::MAX, i64::MIN + 1] {
            let mut b = BytesMut::new();
            numeric_from_i64(i, &mut b);
            assert_eq!(numeric(&b).unwrap(), ValueRef::Int(i), "{i}");
        }
        // 12.5: one digit before the point (12), one after (5000), dscale 1.
        let raw = [0, 2, 0, 0, 0, 0, 0, 1, 0, 12, 0x13, 0x88];
        assert_eq!(numeric(&raw).unwrap(), ValueRef::Real(12.5));
    }

    #[test]
    fn managed_postgres_urls_parse_with_verified_tls() {
        // PlanetScale's and Neon's URLs, as their consoles give them.
        let (c, tls) = pg_config("postgresql://u:p@db.example.com:5432/main?sslmode=verify-full&sslrootcert=system", None).unwrap();
        assert_eq!(c.get_ssl_mode(), SslMode::Require);
        assert_eq!(c.get_dbname(), Some("main"));
        assert!(tls.is_some());
        let (c, tls) = pg_config("postgres://u:p@localhost/main?sslmode=disable&application_name=x", None).unwrap();
        assert_eq!((c.get_ssl_mode(), c.get_application_name()), (SslMode::Disable, Some("x")));
        assert!(tls.is_none());
    }

    #[test]
    fn schema_lock_keys_are_stable() {
        assert_eq!(schema_lock_key("code"), schema_lock_key("code"));
        assert_ne!(schema_lock_key("code"), schema_lock_key("code2"));
        // What every earlier version took: nodes of two versions migrating one schema share it.
        assert_eq!(schema_lock_key("code"), 0x05dc_1c59_a245_5cdb);
    }
}
