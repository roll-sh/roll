//! A made-up engine whose statements do what a test needs, a node serving it, and a client that
//! speaks the protocol by hand.
#![allow(dead_code)]

use futures::future::BoxFuture;
use mysql_engine::Verifier;
use mysql_proto::auth;
use mysql_proto::response::{Change, Column, Ok as Done};
use mysql_proto::{Cursor, Value, Writer, cap, status, ty, value};
use mysql_server::*;
use parking_lot::Mutex;
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub const PASSWORD: &str = "rlmy_correct-horse";

/// Statements, separated by `;`:
/// `rows <n> <length>`, `sleep <ms>`, `begin`, `commit`, `set <text>` and `get` (a variable),
/// `load` (the length of a local file), `kill <id>`, `kill query <id>`, `list`, `fail`,
/// `select <anything>` (each item as text, `@@x` as 64 MB; `$$` is an error, as MySQL's client expects), anything else: OK.
#[derive(Clone, Default)]
pub struct Fake(pub Arc<Counts>);

#[derive(Default)]
pub struct Counts {
    pub opened: AtomicUsize,
    /// No database can be opened.
    pub broken: AtomicBool,
    /// They are being restored: opening one takes until that is over.
    pub restoring: AtomicBool,
    pub closed: AtomicUsize,
    /// Rows statements have made.
    pub rows: AtomicUsize,
    pub interrupted: AtomicUsize,
    /// Sessions that were ended, not put to sleep.
    pub ended: AtomicUsize,
    /// Another node takes every database over.
    pub lost: CancellationToken,
    /// Statements that run, by connection, and what stops them.
    pub running: Mutex<BTreeMap<u32, (String, Stop)>>,
    /// So many milliseconds it takes to say whether a database that is open is still the current one.
    pub current_takes: AtomicU64,
    /// So long takes falling asleep, and waking.
    pub slow: Mutex<Duration>,
    /// Those that are at it now.
    pub between: AtomicUsize,
    /// Closing the next database panics.
    pub breaks: AtomicBool,
    /// The databases are at work, also when nobody uses them.
    pub at_work: AtomicBool,
    /// So many milliseconds of the one processor there is a close needs.
    pub close_computes: AtomicU64,
    pub processor: tokio::sync::Mutex<()>,
    /// And how often one had it for a moment: that says how much was done, however fast the machine is.
    pub slices: AtomicUsize,
}

impl Counts {
    async fn dawdle(&self) {
        let slow = *self.slow.lock();
        if !slow.is_zero() {
            self.between.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(slow).await;
            self.between.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

type Stop = Arc<(AtomicBool, Notify)>;

pub struct FakeDb {
    counts: Arc<Counts>,
    connections: Arc<Connections>,
}

pub struct FakeSession {
    counts: Arc<Counts>,
    connections: Arc<Connections>,
    user: String,
    read_only: bool,
    schema: String,
    variable: String,
    transaction: bool,
    /// `begin <ms>`: rolled back by then, as the store does with one nobody uses.
    over: Option<std::time::Instant>,
    statements: BTreeMap<u32, String>,
    last: u32,
    stop: Stop,
    id: u32,
    killed: CancellationToken,
}

impl Engine for Fake {
    type Database = FakeDb;
    async fn open(&self, id: &str, connections: Arc<Connections>) -> anyhow::Result<FakeDb> {
        anyhow::ensure!(id != "my-broken" && !self.0.broken.load(Ordering::SeqCst), "storage is on fire");
        while self.0.restoring.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        self.0.opened.fetch_add(1, Ordering::SeqCst);
        Ok(FakeDb { counts: self.0.clone(), connections })
    }

    async fn is_current(&self, _: &str, _: &FakeDb) -> bool {
        match self.0.current_takes.load(Ordering::SeqCst) {
            0 => {}
            ms => tokio::time::sleep(Duration::from_millis(ms)).await,
        }
        true
    }

    fn fits(&self, _: &[u8]) -> Result<(), String> {
        Ok(())
    }

    async fn is_restoring(&self, _: &str) -> bool {
        self.0.restoring.load(Ordering::SeqCst)
    }
}

impl FakeDb {
    fn session(&self, start: Start<'_>) -> FakeSession {
        FakeSession {
            counts: self.counts.clone(),
            connections: self.connections.clone(),
            user: start.user.into(),
            read_only: start.user == "reader",
            schema: String::new(),
            variable: String::new(),
            transaction: false,
            over: None,
            statements: BTreeMap::new(),
            last: 0,
            stop: Arc::default(),
            id: start.connection_id,
            killed: CancellationToken::new(),
        }
    }
}

impl Database for FakeDb {
    type Session = FakeSession;

    async fn start(&self, start: Start<'_>) -> Result<FakeSession, SqlError> {
        let mut s = self.session(start);
        if let Some(schema) = start.schema {
            s.use_schema(schema.as_bytes()).await?;
        }
        Ok(s)
    }

    async fn wake(&self, start: Start<'_>, state: &[u8]) -> Result<FakeSession, SqlError> {
        self.counts.dawdle().await;
        let mut s = self.session(start);
        let mut c = Cursor(state);
        let mut text = || String::from_utf8(c.lenenc_bytes().unwrap().to_vec()).unwrap();
        (s.schema, s.variable) = (text(), text());
        s.last = c.u32().unwrap();
        while !c.is_empty() {
            let id = c.u32().unwrap();
            s.statements.insert(id, String::from_utf8(c.lenenc_bytes().unwrap().to_vec()).unwrap());
        }
        Ok(s)
    }

    async fn close(&self) -> anyhow::Result<()> {
        // A little at a time, in turn with the others that close.
        for _ in 0..self.counts.close_computes.load(Ordering::SeqCst).div_ceil(5) {
            let _one = self.counts.processor.lock().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
            self.counts.slices.fetch_add(1, Ordering::SeqCst);
        }
        self.counts.closed.fetch_add(1, Ordering::SeqCst);
        assert!(!self.counts.breaks.swap(false, Ordering::SeqCst), "as asked");
        Ok(())
    }

    fn is_at_work(&self) -> bool {
        self.counts.at_work.load(Ordering::SeqCst)
    }

    async fn lost(&self) {
        self.counts.lost.cancelled().await
    }
}

fn column(name: &str) -> Column {
    Column { name: name.into(), charset: 255, length: 1020, kind: ty::VAR_STRING, ..Column::default() }
}

impl FakeSession {
    fn status(&self) -> u16 {
        status::AUTOCOMMIT | if self.transaction { status::IN_TRANS } else { 0 }
    }

    fn one(&self, out: &mut Results<'_>, cells: &[(&str, String)], more: u16) {
        out.columns(&cells.iter().map(|(n, _)| column(n)).collect::<Vec<_>>(), self.status() | more);
        let binary = out.binary();
        out.row(|o| {
            if binary {
                let mut row = value::Row::new(o, cells.len());
                assert!(cells.iter().all(|(_, v)| row.push(ty::VAR_STRING, Value::Text(v.as_bytes()))));
            } else {
                cells.iter().for_each(|(_, v)| value::text(o, Some(v.as_bytes())));
            }
            Ok::<_, ()>(())
        })
        .unwrap();
        out.done(&Done { status: self.status() | more, ..Done::default() });
    }

    fn check(&self) -> Result<(), SqlError> {
        if self.stop.0.load(Ordering::SeqCst) {
            self.counts.interrupted.fetch_add(1, Ordering::SeqCst);
            return Err(SqlError::new(1317, "70100", "Query execution was interrupted"));
        }
        Ok(())
    }

    async fn run(&mut self, sql: &str, more: u16, out: &mut Results<'_>) -> Result<(), SqlError> {
        let words: Vec<&str> = sql.split_whitespace().collect();
        let n = |i: usize| words.get(i).and_then(|w| w.parse::<usize>().ok()).unwrap_or(0);
        match words.first().map(|w| w.to_ascii_lowercase()).as_deref() {
            Some("rows") => {
                out.columns(&[column("n")], self.status() | more);
                let text = "x".repeat(n(2));
                for i in 0..n(1) {
                    let v = format!("{i}{text}");
                    let binary = out.binary();
                    out.row(|o| {
                        if binary {
                            assert!(value::Row::new(o, 1).push(ty::VAR_STRING, Value::Text(v.as_bytes())));
                        } else {
                            value::text(o, Some(v.as_bytes()));
                        }
                        Ok::<_, ()>(())
                    })
                    .unwrap();
                    self.counts.rows.fetch_add(1, Ordering::SeqCst);
                    out.room().await.map_err(|e| SqlError::new(1158, "08S01", e.to_string()))?;
                    self.check()?;
                }
                out.done(&Done { status: self.status() | more, ..Done::default() });
                return Ok(());
            }
            Some("select") if sql.contains("$$") => return Err(SqlError::new(1064, "42000", "You have an error in your SQL syntax")),
            Some("select") => {
                let items: Vec<(&str, String)> = sql[7..].split(',').map(|i| (i.trim(), if i.trim().starts_with("@@") { "67108864".into() } else { i.trim().to_string() })).collect();
                self.one(out, &items, more);
                return Ok(());
            }
            Some("sleep") => {
                let stopped = async {
                    while !self.stop.0.load(Ordering::SeqCst) {
                        self.stop.1.notified().await;
                    }
                };
                let _ = tokio::time::timeout(Duration::from_millis(n(1) as u64), stopped).await;
                self.check()?;
            }
            Some("begin") => (self.transaction, self.over) = (true, (n(1) > 0).then(|| std::time::Instant::now() + Duration::from_millis(n(1) as u64))),
            Some("commit") => self.transaction = false,
            Some("set") => self.variable = words[1].into(),
            Some("get") => {
                self.one(out, &[("variable", self.variable.clone()), ("schema", self.schema.clone()), ("user", self.user.clone()), ("read_only", self.read_only.to_string())], more);
                return Ok(());
            }
            Some("list") => {
                let mut all: Vec<String> = self.counts.running.lock().values().map(|(sql, _)| sql.clone()).collect();
                all.extend(self.connections.asleep().iter().map(|_| "asleep".to_string()));
                self.one(out, &[("connections", all.join(","))], more);
                return Ok(());
            }
            Some("kill") => {
                if n(1) as u32 == self.id {
                    // Its own: the engine ends the statement, and the connection hears of it after.
                    self.killed.cancel();
                    stop(&self.stop);
                    return self.check();
                }
                let found = if words[1] == "query" {
                    let running = self.counts.running.lock().get(&(n(2) as u32)).map(|r| r.1.clone());
                    running.iter().for_each(stop);
                    self.connections.count() > 0
                } else {
                    self.connections.kill(n(1) as u32)
                };
                if !found {
                    return Err(SqlError::new(1094, "HY000", format!("Unknown thread id: {}", words.last().unwrap())));
                }
                self.check()?;
            }
            Some("load") => {
                out.open_file(b"/some/file").await.map_err(|e| SqlError::new(1158, "08S01", e.to_string()))?;
                let mut bytes = 0;
                while let Some(chunk) = out.file_chunk().await.map_err(|e| SqlError::new(1158, "08S01", e.to_string()))? {
                    bytes += chunk.len();
                    if n(1) > 0 && bytes >= n(1) {
                        return Err(SqlError::new(1062, "23000", "Duplicate entry"));
                    }
                }
                out.done(&Done { affected: bytes as u64, status: self.status() | more, info: "Records: 1", ..Done::default() });
                return Ok(());
            }
            Some("fail") => return Err(SqlError::new(1146, "42S02", "Table 'app.nothing' doesn't exist")),
            None => return Err(SqlError::new(1065, "42000", "Query was empty")),
            _ => {}
        }
        out.done(&Done { status: self.status() | more, ..Done::default() });
        Ok(())
    }
}

fn stop(s: &Stop) {
    s.0.store(true, Ordering::SeqCst);
    s.1.notify_one();
}

impl Session for FakeSession {
    fn settings(&self) -> Settings {
        // `set wait=…`, `set packet=…` and `set read=…` are the variables a connection obeys.
        let of = |name: &str| self.variable.strip_prefix(name).and_then(|v| v.parse::<u64>().ok());
        Settings {
            wait_timeout: Duration::from_millis(of("wait=").unwrap_or(28_800_000)),
            net_read_timeout: Duration::from_secs(of("read=").unwrap_or(30)),
            net_write_timeout: Duration::from_secs(60),
            max_allowed_packet: of("packet=").unwrap_or(64 << 20) as usize,
            status: self.status(),
        }
    }

    fn interrupt(&self) -> engine::Interrupt {
        let stop = self.stop.clone();
        Arc::new(move || self::stop(&stop))
    }

    fn killed(&self) -> BoxFuture<'static, ()> {
        Box::pin(self.killed.clone().cancelled_owned())
    }

    fn new_password(&mut self) -> Option<[u8; 32]> {
        None
    }

    fn traffic(&mut self, _: u64, _: u64) {}

    async fn query(&mut self, sql: &[u8], _: &Sent, multi: bool, out: &mut Results<'_>) -> Result<(), SqlError> {
        self.stop.0.store(false, Ordering::SeqCst);
        let sql = String::from_utf8_lossy(sql).into_owned();
        let parts: Vec<&str> = if multi { sql.split(';').filter(|s| !s.trim().is_empty()).collect() } else { vec![&sql] };
        if parts.is_empty() {
            return self.run("", 0, out).await;
        }
        self.counts.running.lock().insert(self.id, (sql.clone(), self.stop.clone()));
        let mut r = Ok(());
        for (i, part) in parts.iter().enumerate() {
            r = self.run(part.trim(), if i + 1 < parts.len() { status::MORE_RESULTS } else { 0 }, out).await;
            if r.is_err() {
                break;
            }
        }
        self.counts.running.lock().remove(&self.id);
        r
    }

    async fn prepare(&mut self, sql: &[u8]) -> Result<Prepared, SqlError> {
        let sql = String::from_utf8_lossy(sql).into_owned();
        let params = sql.matches('?').count();
        if sql.starts_with("fail") {
            return Err(SqlError::new(1064, "42000", "You have an error in your SQL syntax"));
        }
        self.last += 1;
        let columns = if sql.starts_with("rows") { 1 } else { params };
        self.statements.insert(self.last, sql);
        Ok(Prepared { id: self.last, params: vec![Column::param(); params], columns: vec![column("n"); columns], warnings: 0 })
    }

    async fn execute(&mut self, statement: u32, params: &[Value<'_>], _: &Sent, out: &mut Results<'_>) -> Result<(), SqlError> {
        self.stop.0.store(false, Ordering::SeqCst);
        let sql = self.statements[&statement].clone();
        if params.is_empty() {
            return self.run(&sql, 0, out).await;
        }
        let cells: Vec<(&str, String)> = params.iter().map(|p| ("n", if let Value::Text(t) | Value::Blob(t) = p { String::from_utf8_lossy(t).into_owned() } else { format!("{p:?}") })).collect();
        self.one(out, &cells, 0);
        Ok(())
    }

    fn close(&mut self, statement: u32) {
        assert!(self.statements.remove(&statement).is_some());
    }

    async fn use_schema(&mut self, name: &[u8]) -> Result<Vec<Change>, SqlError> {
        let name = String::from_utf8_lossy(name).into_owned();
        if name == "nosuch" {
            return Err(SqlError::new(1049, "42000", "Unknown database 'nosuch'"));
        }
        self.schema = name.clone();
        Ok(vec![Change::Schema(name)])
    }

    async fn columns(&mut self, _: &[u8], _: &[u8]) -> Result<Vec<Field>, SqlError> {
        Ok(vec![(column("id"), Some(b"0".to_vec())), (column("name"), None)])
    }

    async fn reset(&mut self) -> Result<(), SqlError> {
        (self.variable, self.transaction) = (String::new(), false);
        self.statements.clear();
        Ok(())
    }

    async fn end(self) {
        self.counts.ended.fetch_add(1, Ordering::SeqCst);
    }

    async fn sleep(self) -> Result<Vec<u8>, Self> {
        if self.transaction && self.over.is_none_or(|t| std::time::Instant::now() < t) {
            return Err(self);
        }
        self.counts.dawdle().await;
        let mut state = Vec::new();
        for s in [&self.schema, &self.variable] {
            mysql_proto::wire::put_lenenc_bytes(&mut state, s.as_bytes());
        }
        state.extend_from_slice(&self.last.to_le_bytes());
        for (id, sql) in &self.statements {
            state.extend_from_slice(&id.to_le_bytes());
            mysql_proto::wire::put_lenenc_bytes(&mut state, sql.as_bytes());
        }
        Ok(state)
    }
}

/// `app` and `reader` of any database whose id starts with `my-` (there is no `my-other`), and whoever SQL
/// makes there.
pub struct Users {
    pub local: Arc<LocalUsers>,
    pub lookups: AtomicUsize,
    /// How often it was asked who pays.
    pub payers: AtomicUsize,
    /// A look takes so many milliseconds.
    pub takes: AtomicU64,
    /// It doesn't say who pays for as long as this is so.
    pub says_nothing: AtomicBool,
    pub gone: Mutex<Vec<String>>,
    /// Everybody's password; [`PASSWORD`] if there is none.
    pub password: Mutex<Option<String>>,
    /// And the one before that, with how often it was told that somebody tried it.
    pub before: Mutex<Option<String>>,
    pub tried_old: AtomicUsize,
    pub max_connections: Mutex<Option<u32>>,
    /// Who pays for whatever database is asked for.
    pub owner: Mutex<Option<String>>,
    /// The database whose users can't be read: asked for them, it doesn't answer for as long as this is so.
    pub silent: Mutex<Option<String>>,
}

impl Default for Users {
    fn default() -> Users {
        let local = LocalUsers::new([("app", PASSWORD, false), ("reader", PASSWORD, true)]);
        Users { local, lookups: AtomicUsize::new(0), payers: AtomicUsize::new(0), takes: AtomicU64::new(0), says_nothing: AtomicBool::new(false), gone: Mutex::default(), password: Mutex::default(), before: Mutex::default(), tried_old: AtomicUsize::new(0), max_connections: Mutex::default(), owner: Mutex::default(), silent: Mutex::default() }
    }
}

impl Catalog for Users {
    fn lookup<'a>(&'a self, db: &'a str, user: &'a str) -> BoxFuture<'a, anyhow::Result<Known>> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        let mut known = self.local.known(db, user);
        if !db.starts_with("my-") || db == "my-other" || self.gone.lock().iter().any(|g| g == user) {
            known.logins.clear();
        }
        if let Some(p) = self.password.lock().as_deref() {
            known.logins.iter_mut().for_each(|l| l.verifier = Verifier::Is(auth::verifier(p)));
        }
        if let Some(p) = self.before.lock().as_deref() {
            known.logins.iter_mut().for_each(|l| l.before = Some(mysql_engine::Before { verifier: auth::verifier(p), tried_ms: 0 }));
        }
        known.max_connections = self.max_connections.lock().unwrap_or(20_000);
        Box::pin(async move {
            // (No sleep of nothing: that takes a turn of the runtime, and a catalog that answers at once wouldn't.)
            match self.takes.load(Ordering::SeqCst) {
                0 => {}
                ms => tokio::time::sleep(Duration::from_millis(ms)).await,
            }
            while self.silent.lock().as_deref() == Some(db) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Ok(known)
        })
    }

    fn tried_old<'a>(&'a self, _: &'a str, _: u64, _: &'a mysql_engine::Before) -> BoxFuture<'a, ()> {
        self.tried_old.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }

    fn payer<'a>(&'a self, db: &'a str) -> BoxFuture<'a, Option<budget::Who>> {
        self.payers.fetch_add(1, Ordering::SeqCst);
        let who = self.owner.lock().as_ref().map(|o| budget::Who::new(o, db));
        Box::pin(async move {
            while self.says_nothing.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            who
        })
    }
}

/// The real engine, for a node whose users are `users`.
pub fn mysql(store: Arc<kv_store::Store>, users: &Users) -> Mysql {
    let local = users.local.clone();
    let work = mysql_engine::Work::new(mysql_engine::WorkOptions::new(std::env::temp_dir())).unwrap();
    Mysql { store, work, directory: Box::new(move |db| local.directory(db)) }
}

pub struct Server {
    pub node: Arc<Node<Fake>>,
    pub counts: Arc<Counts>,
    pub users: Arc<Users>,
    pub addr: SocketAddr,
}

/// `my-1` is one customer's, `my-2` another's, and so on.
/// Whose a database is.
type Owner = fn(&str) -> String;

struct Two(Users, Owner);

impl Catalog for Two {
    fn lookup<'a>(&'a self, db: &'a str, user: &'a str) -> BoxFuture<'a, anyhow::Result<Known>> {
        self.0.lookup(db, user)
    }

    fn payer<'a>(&'a self, db: &'a str) -> BoxFuture<'a, Option<budget::Who>> {
        Box::pin(async move { Some(budget::Who::new(&(self.1)(db), db)) })
    }
}

/// A node with the real engine and the databases of two customers.
pub async fn two(cfg: Config) -> SocketAddr {
    several(cfg, 2).await
}

pub async fn several(cfg: Config, customers: usize) -> SocketAddr {
    databases_of(cfg, customers, |db| format!("owner of {db}")).await
}

/// So many databases, whose owners `owner` says.
pub async fn databases_of(cfg: Config, databases: usize, owner: Owner) -> SocketAddr {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let store = kv_store::Store::new(tenant_log::Log::start("node", bucket, Default::default()).await.unwrap(), Default::default()).unwrap();
    for n in 1..=databases {
        store.create(&format!("mysql/my-{n}"), Duration::from_secs(3600)).await.unwrap();
    }
    let users = Users::default();
    let engine = mysql(store, &users);
    let node = Node::new(cfg, Arc::new(Two(users, owner)), engine);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.serve_listener(listener, None));
    addr
}

/// So many bytes, for whoever comes first.
pub fn bytes(n: usize) -> budget::Share {
    budget::Share { node: n, owner: n, database: n }
}

/// Sleep soon, so that tests needn't wait.
pub fn quick() -> Config {
    Config { sleep_after: Duration::from_millis(60), unload_after: Duration::from_millis(40), grace: Duration::from_millis(300), spread: Duration::from_millis(50), domain: Some("mysql.localhost".into()), ..Config::default() }
}

pub async fn server(cfg: Config, tls: Option<tokio_rustls::TlsAcceptor>) -> Server {
    let (engine, users) = (Fake::default(), Arc::new(Users::default()));
    let counts = engine.0.clone();
    let node = Node::new(cfg, users.clone(), engine);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.clone().serve_listener(listener, tls));
    Server { node, counts, users, addr }
}

/// Wait until `f` holds, for a few seconds at most.
pub async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..1000 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("never: {what}");
}

pub const CAPS: u32 = cap::SERVER & !(cap::COMPRESS | cap::ZSTD | cap::QUERY_ATTRIBUTES | cap::CONNECT_WITH_DB);

/// TLS for the server, and for clients that trust it.
pub fn tls_ends() -> (tokio_rustls::TlsAcceptor, tokio_rustls::TlsConnector) {
    use tokio_rustls::rustls;
    let ck = rcgen::generate_simple_self_signed(vec!["*.mysql.localhost".into()]).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ck.cert.der().clone()).unwrap();
    let provider = roll_tls::provider(rustls::crypto::ring::default_provider);
    let client = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
    (mysql_server::tls_acceptor(ck.cert.pem().as_bytes(), ck.signing_key.serialize_pem().as_bytes()).unwrap(), tokio_rustls::TlsConnector::from(Arc::new(client)))
}

/// Log in over TLS as `user`, a name with its database's.
pub async fn with_tls<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(io: S, connector: tokio_rustls::TlsConnector, user: &str, schema: Option<&str>) -> Client<tokio_rustls::client::TlsStream<S>> {
    // The SSLRequest, by hand.
    let mut c = Client { io, seq: 0, id: 0, caps: CAPS | cap::SSL };
    let (id, nonce) = greeting(&c.recv().await.unwrap());
    let login = login(c.caps, user, &scramble(PASSWORD, &nonce), schema, "caching_sha2_password");
    c.send(&login[..32]).await;
    let host = format!("{}.mysql.localhost", user.rsplit_once('.').unwrap().1);
    let io = connector.connect(host.try_into().unwrap(), c.io).await.unwrap();
    let mut c = Client { io, seq: c.seq, id, caps: c.caps };
    c.send(&login).await;
    assert_eq!((c.recv().await.unwrap(), c.recv().await.unwrap()[0]), (vec![1, 3], 0));
    c
}

tokio::task_local! {
    /// So long this task's clients wait for a packet, if it isn't [`IN_TIME`].
    pub static PATIENCE: Duration;
}
/// (Only so that no test waits for ever: among eighty that compute the last one has its answer after 20 s in a debug build.)
const IN_TIME: Duration = Duration::from_secs(60);

/// A client by hand.
pub struct Client<S = TcpStream> {
    pub io: S,
    pub seq: u8,
    pub id: u32,
    pub caps: u32,
}

/// What a client answers `nonce` with.
pub fn scramble(password: &str, nonce: &[u8]) -> Vec<u8> {
    let sha = |d: &[u8]| <[u8; 32]>::from(Sha256::digest(d));
    let once = sha(password.as_bytes());
    let mask = sha(&[&sha(&once)[..], nonce].concat());
    once.iter().zip(mask).map(|(a, b)| a ^ b).collect()
}

/// The greeting's connection id and nonce.
pub fn greeting(p: &[u8]) -> (u32, Vec<u8>) {
    let mut c = Cursor(&p[1..]);
    c.nul().unwrap();
    let id = c.u32().unwrap();
    let mut nonce = c.take(8).unwrap().to_vec();
    c.take(1 + 2 + 1 + 2 + 2 + 1 + 10).unwrap();
    nonce.extend_from_slice(c.take(12).unwrap());
    (id, nonce)
}

pub fn login(caps: u32, user: &str, auth: &[u8], schema: Option<&str>, plugin: &str) -> Vec<u8> {
    let caps = if schema.is_some() { caps | cap::CONNECT_WITH_DB } else { caps };
    let mut p = caps.to_le_bytes().to_vec();
    p.extend_from_slice(&(1u32 << 24).to_le_bytes());
    p.push(255);
    p.extend_from_slice(&[0; 23]);
    p.extend_from_slice(user.as_bytes());
    p.push(0);
    mysql_proto::wire::put_lenenc_bytes(&mut p, auth);
    if let Some(s) = schema {
        p.extend_from_slice(s.as_bytes());
        p.push(0);
    }
    p.extend_from_slice(plugin.as_bytes());
    p.extend_from_slice(&[0, 0, 3]);
    p
}

impl Client {
    pub async fn connect(addr: SocketAddr, user: &str) -> Client {
        Client::with(TcpStream::connect(addr).await.unwrap(), CAPS, user, None).await.unwrap()
    }

    /// With a password of one's own; the error's packet if that fails.
    pub async fn log_in(addr: SocketAddr, user: &str, password: &str) -> Result<Client, Vec<u8>> {
        Client::with_password(TcpStream::connect(addr).await.unwrap(), CAPS, user, None, password).await
    }
}

impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> Client<S> {
    /// Log in with the right password; the error's packet if that fails.
    pub async fn with(io: S, caps: u32, user: &str, schema: Option<&str>) -> Result<Client<S>, Vec<u8>> {
        Client::with_password(io, caps, user, schema, PASSWORD).await
    }

    pub async fn with_password(io: S, caps: u32, user: &str, schema: Option<&str>, password: &str) -> Result<Client<S>, Vec<u8>> {
        let mut c = Client { io, seq: 0, id: 0, caps };
        let g = c.recv().await.unwrap();
        let (id, nonce) = greeting(&g);
        c.id = id;
        c.send(&login(caps, user, &scramble(password, &nonce), schema, "caching_sha2_password")).await;
        let r = c.recv().await.unwrap();
        if r != [1, 3] {
            return Err(r);
        }
        let ok = c.recv().await.unwrap();
        if ok[0] == 0 { Ok(c) } else { Err(ok) }
    }

    pub async fn send(&mut self, payload: &[u8]) {
        let mut w = Writer { out: Vec::new(), seq: self.seq };
        w.packet(|o| o.extend_from_slice(payload));
        self.seq = w.seq;
        self.io.write_all(&w.out).await.unwrap();
        self.io.flush().await.unwrap();
    }

    /// The next packet; `None` when the server closed the connection.
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        let read = async {
            let mut h = [0; 4];
            self.io.read_exact(&mut h).await.ok()?;
            assert_eq!(h[3], self.seq, "sequence numbers");
            self.seq = h[3].wrapping_add(1);
            let mut p = vec![0; u32::from_le_bytes([h[0], h[1], h[2], 0]) as usize];
            self.io.read_exact(&mut p).await.ok()?;
            Some(p)
        };
        tokio::time::timeout(PATIENCE.try_with(|p| *p).unwrap_or(IN_TIME), read).await.expect("an answer in time")
    }

    pub async fn command(&mut self, payload: &[u8]) {
        self.seq = 0;
        self.send(payload).await;
    }

    /// A command whose answer is one packet.
    pub async fn ask(&mut self, payload: &[u8]) -> Vec<u8> {
        self.command(payload).await;
        self.recv().await.expect("an answer")
    }

    /// All packets of one result.
    pub async fn result(&mut self) -> Vec<Vec<u8>> {
        let mut all = vec![self.recv().await.expect("an answer")];
        if matches!(all[0][0], 0 | 0xff) {
            return all;
        }
        let mut ends = if self.caps & cap::DEPRECATE_EOF == 0 { 2 } else { 1 };
        while ends > 0 {
            let p = self.recv().await.expect("more of the result");
            if p[0] == 0xff {
                ends = 0;
            } else if p[0] == 0xfe && p.len() < 100 {
                ends -= 1;
            }
            all.push(p);
        }
        all
    }

    /// Run `sql`; the first row's values, or the error's number and message.
    pub async fn query(&mut self, sql: &str) -> Result<Vec<String>, (u16, String)> {
        self.command(&[b"\x03", sql.as_bytes()].concat()).await;
        let r = self.result().await;
        if let Some(e) = r.iter().find(|p| p[0] == 0xff) {
            return Err(error(e));
        }
        if r[0][0] == 0 {
            return Ok(Vec::new());
        }
        let columns = r[0][0] as usize;
        let skip = 1 + columns + (self.caps & cap::DEPRECATE_EOF == 0) as usize;
        let mut c = Cursor(&r[skip]);
        Ok((0..columns).filter_map(|_| c.lenenc_bytes().ok()).map(|b| String::from_utf8_lossy(b).into_owned()).collect())
    }
}

pub fn error(p: &[u8]) -> (u16, String) {
    assert_eq!(p[0], 0xff, "{p:?}");
    let text = String::from_utf8_lossy(&p[3..]).into_owned();
    (u16::from_le_bytes([p[1], p[2]]), text)
}

/// The status of an OK, or of an OK that ends rows.
pub fn status_of(p: &[u8]) -> u16 {
    let mut c = Cursor(&p[1..]);
    c.lenenc().and(c.lenenc()).unwrap();
    c.u16().unwrap()
}

/// Databases by name, for a cluster of nodes in one process.
pub type Places = Arc<Mutex<HashMap<String, String>>>;
