//! The database registry: many databases in one process. A database is opened when a session
//! connects and closed again once nobody has used it for a while, so an idle database costs
//! no memory, only its files.

use crate::catalog::report::Class;
use crate::catalog::{Catalog, Doubt};
use crate::catalog::shared::{OidGen, SharedCatalog};
use crate::error::{Error, Result, code, internal};
use crate::session::Session;
use crate::session::state::{Activity, Cluster, DATCONNLIMIT_UNLIMITED, DbOptions, SessionState};
use crate::storage::cache::BlockCache;
use crate::storage::{Store, StoreOptions};
use crate::txn::{Database, Isolation, Txn};
use crate::types::collation::{DbDefault, DbLocale};
use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// About how many bytes of row data the storage upgrade moves per transaction.
static UPGRADE_BATCH_BYTES: AtomicUsize = AtomicUsize::new(32 << 20);
/// Batch transactions the storage upgrade has committed (tests count them).
static UPGRADE_BATCHES: AtomicUsize = AtomicUsize::new(0);
/// Fail the upgrade after this many batches (tests of an interrupted upgrade; 0: never).
static UPGRADE_STOP_AFTER: AtomicUsize = AtomicUsize::new(0);
/// Index ids in a table's key space (no index's) under which the storage upgrade keeps its
/// staged rows, its map of old keys to new ones, and the mark that every row is staged.
const UPGRADE_STAGE_ROWS: u32 = u32::MAX - 1;
const UPGRADE_STAGE_MAP: u32 = u32::MAX - 2;
const UPGRADE_STAGED: u32 = u32::MAX - 3;

#[derive(Clone, Debug)]
pub struct EngineOptions {
    pub data_dir: PathBuf,
    /// Block cache shared by every open database.
    pub cache_bytes: usize,
    pub memtable_bytes: usize,
    /// fsync the WAL on commit.
    pub sync: bool,
    /// Close a database this long after its last session ends (`Duration::MAX`: never).
    pub idle_close: Duration,
    /// The superuser every new database is bootstrapped with.
    pub superuser: String,
    /// Its password; None leaves it without one (trust authentication only).
    pub password: Option<String>,
    /// Server-side file access (`pg_read_file`, server-side `lo_import` / `lo_export`,
    /// `COPY ... FROM / TO '<file>'`) for the roles Postgres allows, confined to this
    /// directory (see `server_files`). None (the default): refused for every role.
    pub server_files: Option<PathBuf>,
    /// Server programs (`COPY ... FROM / TO PROGRAM`, file_fdw's `program` option) for the
    /// roles Postgres allows, run through the shell in the server files directory (else the
    /// data directory; see `server_programs`). false (the default): refused for every role.
    pub server_programs: bool,
    /// Libraries loaded at server start (`shared_preload_libraries`): `pg_stat_statements`
    /// collects statement statistics from then on.
    pub shared_preload_libraries: Vec<String>,
    /// initdb's locale and encoding options, for a new data directory (an existing one keeps
    /// what it was made with). The default is initdb's `--locale=C --encoding=UTF8`.
    pub locale: crate::types::collation::dblocale::InitdbLocale,
    /// Where outbound connections (dblink, postgres_fdw) may go: `local` (the engine
    /// itself, reached without a host), `host[:port]`, `*[:port]`, `addr/bits` (see
    /// `remote::outbound`). Empty (the default): refused for every role.
    pub outbound: Vec<String>,
    /// max_prepared_transactions: how many transactions may be prepared at once (PREPARE
    /// TRANSACTION). 0 (the default, as PostgreSQL's): two-phase commit is disabled.
    pub max_prepared_transactions: usize,
    /// Client authentication rules (pg_hba.conf / pg_ident.conf; none: the server's
    /// `--auth` rule for every connection).
    pub auth_files: crate::sysconf::AuthFiles,
    /// Run-time parameters set on the command line (`postgres -c name=value`; PGC_S_ARGV):
    /// above the configuration files, as pg_settings' "command line".
    pub settings: Vec<(String, String)>,
}

impl Default for EngineOptions {
    fn default() -> Self {
        EngineOptions {
            data_dir: PathBuf::from(".roll/engine"),
            cache_bytes: 64 << 20,
            memtable_bytes: 8 << 20,
            sync: true,
            idle_close: Duration::from_secs(60),
            superuser: "postgres".into(),
            password: None,
            server_files: None,
            server_programs: false,
            shared_preload_libraries: Vec::new(),
            locale: Default::default(),
            outbound: Vec::new(),
            max_prepared_transactions: 0,
            auth_files: Default::default(),
            settings: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DbEntry {
    name: String,
    oid: u32,
    owner: String,
    /// template0 does not accept connections.
    #[serde(default = "yes")]
    allow_connections: bool,
    /// Its encoding and locale (None: a registry from before they were kept, libc C).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    locale: Option<DbLocale>,
    /// datistemplate (None: a registry from before it was kept, where template0 and
    /// template1 are the templates; `Engine::open` fills it in).
    #[serde(default)]
    is_template: Option<bool>,
    /// datconnlimit: DATCONNLIMIT_UNLIMITED, a limit, or DATCONNLIMIT_INVALID_DB.
    #[serde(default = "unlimited")]
    conn_limit: i32,
    /// datminmxid (None: initdb's, FirstMultiXactId, which bounds no truncation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min_mxid: Option<crate::txn::multixact::MinMxid>,
}

impl DbEntry {
    fn locale(&self) -> DbLocale {
        self.locale.clone().unwrap_or_default()
    }
}

fn yes() -> bool {
    true
}

fn unlimited() -> i32 {
    DATCONNLIMIT_UNLIMITED
}

impl DbEntry {
    fn options(&self) -> DbOptions {
        DbOptions {
            is_template: self.is_template.unwrap_or(false),
            allow_connections: self.allow_connections,
            conn_limit: self.conn_limit,
        }
    }

    fn set_options(&mut self, o: DbOptions) {
        self.is_template = Some(o.is_template);
        self.allow_connections = o.allow_connections;
        self.conn_limit = o.conn_limit;
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Registry {
    /// Oids below this may be in use (the cluster's oid counter starts here).
    next_oid: u32,
    databases: Vec<DbEntry>,
    /// The cluster-wide catalogs and their version (None: a registry from before they were
    /// kept here, when every database had its own roles and oid counter).
    #[serde(default)]
    shared: Option<Arc<SharedCatalog>>,
    #[serde(default)]
    shared_version: u64,
    /// The commit that is making the cluster-wide catalogs' next version: written before it, gone
    /// with the version it made. Found at a start, its database's copy says whether it committed
    /// (`Engine::settle_shared`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    changing: Option<Changing>,
    /// Transaction ids below this may have been handed out.
    #[serde(default)]
    next_xid: u64,
    /// The oldest transaction id whose status is still known (Postgres's oldestClogXid):
    /// a cluster starts where initdb leaves Postgres's, its earlier ids frozen. 0: a registry
    /// from before this was kept (every id known).
    #[serde(default)]
    oldest_xid: u64,
    /// What initdb wrote to postgresql.conf from its locale options (lc_messages,
    /// lc_monetary, lc_numeric, lc_time; empty: C, a registry from before they were kept).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    config: Vec<(String, String)>,
    /// Databases that may hold prepared transactions' state records (added before a
    /// transaction there prepares): opened at startup to recover them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    prepared_dbs: BTreeSet<u32>,
    /// The WAL position at the last clean shutdown (pg_current_wal_lsn resumes after it;
    /// 0: none kept).
    #[serde(default)]
    wal_lsn: u64,
    /// WAL positions below this may have been handed out (`repl::lsn`).
    #[serde(default)]
    next_lsn: u64,
    /// Set while a server has the data directory open and cleared by a clean shutdown. If it
    /// is still set at the next start, that server crashed, and unlogged relations are reset
    /// (`Engine::unlogged_reset`).
    #[serde(default)]
    running: bool,
    /// pg_control's time: when this server last started or shut down cleanly (microseconds
    /// since 2000-01-01; 0: not kept, a registry from before it was).
    #[serde(default)]
    time: i64,
}

impl Registry {
    /// Who owns `d` for a catalog that doesn't say (`shared::DatabaseAttrs::owner`): as CREATE DATABASE left it. (Not the
    /// entry's owner, which is the next one's as soon as ALTER DATABASE .. OWNER TO has committed: another database's
    /// catalog gets owner and ACL together a moment later. A session there read the new owner beside the old ACL.)
    fn unsaid_owner(&self, d: &DbEntry) -> u32 {
        let first = |s: &Arc<SharedCatalog>| s.databases.get(&d.oid).and_then(|a| a.first_owner);
        let named = |s: &Arc<SharedCatalog>| s.roles.values().find(|x| x.name == d.owner).map(|x| x.oid);
        self.shared.as_ref().and_then(|s| first(s).or_else(|| named(s))).unwrap_or(crate::catalog::BOOTSTRAP_SUPERUSER_OID)
    }
}

/// `Registry::changing`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Changing {
    /// The database that commits it (its oid).
    db: u32,
    /// The version it makes, and those catalogs' hash (`SharedCatalog::hash`).
    version: u64,
    hash: u64,
    /// How many starts in a row have been opening the database when they ended.
    #[serde(default)]
    tries: u32,
}

/// What the startup process reports of the last server's end (StartupXLOG's lines).
#[derive(Clone, Debug)]
pub struct StartupReport {
    /// The last server crashed (or was stopped by an immediate shutdown).
    pub crashed: bool,
    /// pg_control's time before this start ("shut down at", "last known up at").
    pub last_time: i64,
    /// Where redo starts (the last clean shutdown's position) and where the WAL resumes.
    pub redo_start: u64,
    pub resumed: u64,
    /// The main thread's CPU (user, system; microseconds) and the time the start took.
    pub cpu: (i64, i64),
    pub elapsed: std::time::Duration,
    /// The startup process's LOG line about the statistics file, when it was discarded
    /// ("corrupted statistics file ...").
    pub stats_log: Option<String>,
    /// The postmaster's LOG line when pg_stat_statements' file was discarded ("ignoring
    /// invalid data in file ...").
    pub pgss_log: Option<String>,
}

/// A connected client, for pg_stat_activity and cancel / terminate.
/// A backend's pg_stat_activity entry (`Backend::activity`, `Engine::activity_slot`). Lock
/// order: the backends table, then an entry.
pub type ActivitySlot = Arc<Mutex<Activity>>;

/// Whether a client backend of database `oid` runs a statement (pg_stat_activity's
/// "active"): a store's reclaim thread waits until none does. A lock another thread holds
/// counts as running (the thread looks again later; it never waits on a lock here).
fn statement_running(backends: &Mutex<HashMap<i32, Backend>>, oid: u32) -> bool {
    let Some(map) = backends.try_lock() else { return true };
    map.values().any(|b| b.database == oid && runs_statement(b))
}

/// Whether `b` is a client's that runs a statement. (A lock another thread holds counts as running.)
fn runs_statement(b: &Backend) -> bool {
    b.activity.try_lock().is_none_or(|a| a.backend_type.is_none() && matches!(a.state.as_str(), "active" | "fastpath function call"))
}

/// A backend's cancel key (MyCancelKey): 4 random bytes for a protocol 3.0 or 3.1 client,
/// 32 (MAX_CANCEL_KEY_LENGTH) for 3.2 and later; none for a backend without a client.
#[derive(Clone, Copy)]
pub struct CancelKey {
    len: u8,
    bytes: [u8; 32],
}

impl CancelKey {
    const NONE: CancelKey = CancelKey { len: 0, bytes: [0; 32] };

    /// A random key of `len` bytes (at most 32).
    pub fn random(len: usize) -> CancelKey {
        let mut k = CancelKey { len: len.min(32) as u8, bytes: [0; 32] };
        let _ = getrandom::fill(&mut k.bytes[..k.len as usize]);
        k
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

struct Backend {
    key: CancelKey,
    database: u32,
    instance: Option<u64>,
    cancel: Option<Arc<AtomicBool>>,
    /// A client backend's socket, and whether its thread waits in a read for the client.
    socket: Option<(Arc<TcpStream>, Arc<AtomicBool>)>,
    terminated: Arc<AtomicBool>,
    /// Messages the server loop started reading (`read_counter`).
    reads: Arc<AtomicU64>,
    /// Its pg_stat_activity entry, under a lock of its own (`ActivitySlot`).
    activity: ActivitySlot,
    /// Its proc array slot, once it has one (`assign_proc`).
    proc: Option<Arc<crate::txn::procs::Proc>>,
}

/// The open databases, and those whose store is closing. A database's files aren't opened
/// again until its old store is done with them: opening a store clears out what a closing
/// one may still be writing (the files it flushes to, its MANIFEST.tmp, the WAL it retires).
#[derive(Default)]
struct OpenDbs {
    dbs: HashMap<u32, Arc<Database>>,
    closing: HashSet<u32>,
    /// The databases being opened, outside this lock (`Engine::open_db`): each by one
    /// thread, which the others wanting that database wait for (`reopenable`). With the
    /// database itself once its counters are in place, for `db_stats`.
    opening: HashMap<u32, Option<Arc<Database>>>,
    /// The cumulative statistics of databases closed while idle, until they open again (a
    /// database's counters go on across its closes, as a server's do).
    kept: HashMap<u32, crate::exec::pgstat::Shared>,
}

/// A database being closed (or kept closed while its files are copied, renamed or removed):
/// it is opened again only once this drops.
struct Closing<'a> {
    engine: &'a Engine,
    oid: u32,
}

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        self.engine.open.lock().closing.remove(&self.oid);
        self.engine.reopenable.notify_all();
    }
}

/// A database being opened by this thread (`OpenDbs::opening`): open, or failed to, once
/// this drops, and those waiting for it look again.
struct Opening<'a> {
    engine: &'a Engine,
    oid: u32,
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        self.engine.open.lock().opening.remove(&self.oid);
        self.engine.reopenable.notify_all();
    }
}

/// What `Engine::claim_open` found.
enum Claim<'a> {
    Open(Arc<Database>),
    Mine(Opening<'a>),
}

/// A test's hold on one point of the engine ("open <database>": where a database's open
/// starts; "shared catalog commit": a commit of the cluster-wide catalogs, `shared_lock`
/// just taken; "relation lock <name> <mode>": a DDL command about to lock a relation in
/// that lock mode (`ShareUpdateExclusiveLock`, ...),
/// `Ddl::note_lock`; "serializable snapshot <pid>": a SERIALIZABLE transaction about to be
/// registered with its snapshot; "serializable commit <pid>": one's commit visible, SSI not
/// told yet; "index models <table>": a modelled table's rows read for the models of
/// indexes it lacks, `sizing::ensure`; "claim <database>", "opened <database>", "publish <database>",
/// "published <database>", "prepared shared <database>", "reopen prepared": an opening about to be claimed (under `open`), done but not
/// told, about to be told (under `SharedLocks`' lock), told, and its prepared transactions' locks on shared objects about to be held
/// in the others (under `TwoPhase`'s list)), and how many threads wait there now.
static HOLD: Mutex<(Option<String>, usize)> = Mutex::new((None, 0));

/// The database whose openings fail by a failed sync, for tests, and how many did.
#[cfg(test)]
pub(crate) static FAIL_OPENINGS: Mutex<(String, usize)> = Mutex::new((String::new(), 0));

/// Whether `HOLD` names a point: all that is read where none does.
static HOLDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Hold every thread that comes to `point` there, until this is called again (None: hold
/// none) or a minute has passed: for tests of what waits for what.
#[doc(hidden)]
pub fn hold_for_test(point: Option<&str>) {
    let mut h = HOLD.lock();
    h.0 = point.map(str::to_owned);
    HOLDS.store(point.is_some(), Ordering::SeqCst);
}

/// How many threads `hold_for_test` holds now.
#[doc(hidden)]
pub fn held_for_test() -> usize {
    HOLD.lock().1
}

#[inline]
pub(crate) fn hold_at(point: impl FnOnce() -> String) {
    if HOLDS.load(Ordering::Relaxed) {
        hold_here(point);
    }
}

#[cold]
fn hold_here(point: impl FnOnce() -> String) {
    let mut h = HOLD.lock();
    if h.0.is_none() {
        return;
    }
    let point = point();
    // (Several points, by `|`: each let go once it is named no more.)
    let held = |h: &Option<String>| h.as_deref().is_some_and(|at| at.split('|').any(|p| p == point));
    if !held(&h.0) {
        return;
    }
    h.1 += 1;
    let until = std::time::Instant::now() + Duration::from_secs(60);
    while held(&h.0) && std::time::Instant::now() < until {
        drop(h);
        std::thread::sleep(Duration::from_millis(2));
        h = HOLD.lock();
    }
    h.1 -= 1;
}

pub struct Engine {
    opts: EngineOptions,
    cache: Arc<BlockCache>,
    registry: Mutex<Registry>,
    open: Mutex<OpenDbs>,
    /// The databases whose unlogged relations still have to be reset when they first open,
    /// because the last server crashed. Each is reset once per process.
    unlogged_reset: Mutex<std::collections::HashSet<u32>>,
    /// Signalled when a database stops closing (`OpenDbs::closing`).
    reopenable: Condvar,
    /// Held while committing catalog changes, so the cluster-wide catalogs change one
    /// transaction at a time and reach every open database in order.
    shared_lock: Mutex<()>,
    /// Locks on roles and other shared objects, across the databases.
    shared_objects: Arc<crate::txn::sharedlocks::SharedLocks>,
    /// The newest version of the cluster-wide catalogs whose commit has returned (or is
    /// about to: every open database has it by then, `sync_open`). A database whose copy is
    /// at least this new misses no change a client was told of (`ensure_synced`).
    shared_acked: AtomicU64,
    /// Recent versions of the cluster-wide catalogs, for merging a transaction's changes to
    /// an older one into the current one.
    shared_history: Mutex<std::collections::VecDeque<(u64, Arc<SharedCatalog>)>>,
    oids: Arc<OidGen>,
    xids: Arc<crate::txn::xids::Xids>,
    /// The cluster's prepared transactions.
    twophase: Arc<crate::txn::twophase::TwoPhase>,
    /// The cluster's fixed-numbered statistics and WAL position, shared by its databases.
    stats: crate::exec::pgstat::ClusterStats,
    /// WAL positions and replication slots.
    repl: Arc<crate::repl::Repl>,
    /// (Shared with the stores' reclaim threads: `statement_running`.)
    backends: Arc<Mutex<HashMap<i32, Backend>>>,
    /// The proc array's slots (virtual transaction ids).
    procs: Arc<crate::txn::procs::Procs>,
    /// max_connections and autovacuum_worker_slots (where the launchers' slots are).
    proc_sizes: (usize, usize),
    next_pid: AtomicI32,
    started: i64,
    stopped: AtomicBool,
    /// A smart or fast shutdown is under way: connections are refused.
    refusing: AtomicBool,
    startup: Mutex<Option<StartupReport>>,
    me: Weak<Engine>,
    /// Its stores' `txn_spill_bytes`: the default when it was opened.
    txn_spill_bytes: usize,
    server_files: Option<crate::server_files::ServerFiles>,
    /// The directory server programs run in, when they're allowed.
    server_programs: Option<PathBuf>,
    statements: Option<crate::ext::pg_stat_statements::Store>,
    /// The outbound allow-list (None: refused).
    outbound: Option<crate::remote::outbound::Outbound>,
    /// The address the server listens on (`server::serve`), which connections without a host
    /// reach.
    listen: std::sync::OnceLock<std::net::SocketAddr>,
    /// postgresql.conf / postgresql.auto.conf.
    conf: crate::sysconf::ServerConfig,
    /// The parameters the command line set (source "command line").
    argv: Vec<(String, String)>,
    /// Logical replication apply workers and their launcher.
    workers: Arc<crate::repl::apply::Workers>,
    /// The autovacuum launcher and its workers.
    autovacuum: Arc<crate::autovacuum::Launcher>,
}

impl Drop for Engine {
    /// (An engine dropped without `shutdown`: the autovacuum launcher's thread ends too.)
    fn drop(&mut self) {
        self.autovacuum.dropped();
    }
}

const REGISTRY_FILE: &str = "databases.json";

/// How long a CancelRequest's connection waits for its backend to act on the cancel before
/// it closes (`Engine::cancel_request`).
pub const CANCEL_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// For testing an upgrade killed half way: `upgrade_index_keys` fails after this many indexes.
#[doc(hidden)]
pub static INDEX_UPGRADE_STOP: AtomicUsize = AtomicUsize::new(usize::MAX);

/// `Catalog::unbuilt_indexes` of an index that was valid when the upgrade began and whose turn has not come.
const NOT_REBUILT: &str = "it was valid, and its rebuild has not run";

/// What a function that can't be run in an index build mostly lacks.
const LOAD_BY_ROOT: &str = "Its rows can only be loaded through it: dump it with pg_dump --load-via-partition-root (18's does so by itself)";
const FIND_NAMES: &str = "a function an index calls has to find what it uses whatever the search_path: name the schema in it, or give it SET search_path";

impl Engine {
    /// The server's listening address (the first one noted), for connections the engine
    /// makes to itself (dblink, postgres_fdw without a host).
    /// The configuration files and client authentication rules.
    pub fn server_conf(&self) -> &crate::sysconf::ServerConfig {
        &self.conf
    }

    /// A parameter the server's command line set.
    pub fn command_line_value(&self, name: &str) -> Option<&str> {
        self.argv.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// Every parameter the server's command line set, in order.
    pub fn command_line_values(&self) -> &[(String, String)] {
        &self.argv
    }

    pub fn note_listen_addr(&self, addr: std::net::SocketAddr) {
        let _ = self.listen.set(addr);
    }

    pub fn open(opts: EngineOptions) -> Result<Arc<Engine>> {
        let opening = std::time::Instant::now();
        let server_files = match &opts.server_files {
            Some(d) => Some(crate::server_files::ServerFiles::new(d).map_err(|e| {
                internal(format!("server files directory \"{}\": {e}", d.display()))
            })?),
            None => None,
        };
        let server_programs = if opts.server_programs {
            Some(match &server_files {
                Some(sf) => PathBuf::from(sf.dir()),
                None => std::path::absolute(&opts.data_dir)?,
            })
        } else {
            None
        };
        let outbound = if opts.outbound.is_empty() {
            None
        } else {
            Some(crate::remote::outbound::Outbound::parse(&opts.outbound).map_err(internal)?)
        };
        crate::storage::durable::create_dir_all_synced(&opts.data_dir.join("base"))?;
        let path = opts.data_dir.join(REGISTRY_FILE);
        let mut registry: Registry = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)
                .map_err(|e| internal(format!("bad {REGISTRY_FILE}: {e}")))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // initdb: the template databases' locale, and postgresql.conf's lc_*.
                let init = crate::types::collation::dblocale::initdb(&opts.locale, &|v| {
                    std::env::var(v).ok()
                })
                .map_err(|e| internal(format!("initdb: {}", e.message)))?;
                let owner = opts.superuser.clone();
                let entry = |name: &str, oid, allow| DbEntry {
                    name: name.into(),
                    oid,
                    owner: owner.clone(),
                    allow_connections: allow,
                    // (template0 records no collation version.)
                    locale: Some(DbLocale {
                        collversion: init.db.collversion.clone().filter(|_| oid != 4),
                        ..init.db.clone()
                    }),
                    is_template: Some(name != "postgres"),
                    conn_limit: DATCONNLIMIT_UNLIMITED,
                    min_mxid: None,
                };
                let r = Registry {
                    next_oid: 16384,
                    next_xid: crate::txn::xids::INITDB_XID,
                    oldest_xid: crate::txn::xids::INITDB_XID,
                    databases: vec![
                        entry("template1", 1, true),
                        entry("template0", 4, false),
                        entry("postgres", 5, true),
                    ],
                    config: init.config.clone(),
                    // (initdb's shutdown: "database system was shut down at" its time.)
                    time: crate::types::datetime::Clock::system().now(),
                    ..Registry::default()
                };
                write_registry(&opts.data_dir, &r, opts.sync)?;
                r
            }
            Err(e) => return Err(e.into()),
        };
        // A registry from before datistemplate was kept: initdb's templates are.
        for d in registry.databases.iter_mut().filter(|d| d.is_template.is_none()) {
            d.is_template = Some(d.name == "template0" || d.name == "template1");
        }
        // Still running at the last start, so no clean shutdown since: a crash.
        let crashed = registry.running;
        if crashed {
            info!("database system was not properly shut down; resetting unlogged relations");
        }
        let (last_time, redo_start) = (registry.time, registry.wal_lsn);
        // The cumulative statistics the last clean shutdown wrote (none after a crash: they
        // start again), the file removed (pgstat_restore_stats / pgstat_discard_stats).
        let (mut saved_stats, stats_log) = crate::exec::pgstat::file::take(&opts.data_dir, registry.wal_lsn, crashed);
        registry.running = true;
        registry.time = crate::types::datetime::Clock::system().now();
        // (Durable before anything is written: a crash from here on must be seen as one.)
        write_registry(&opts.data_dir, &registry, opts.sync)?;
        let unlogged_reset = if crashed { registry.databases.iter().map(|d| d.oid).collect() } else { Default::default() };
        // The configuration files; the postmaster parameters the engine uses take their values
        // from them unless the command line gave one.
        let mut conf = crate::sysconf::ServerConfig::open(Some(opts.data_dir.clone()), &registry.config);
        conf.set_auth_files(opts.auth_files.clone());
        let mut opts = opts;
        let mut argv = Vec::new();
        for (k, v) in std::mem::take(&mut opts.settings) {
            use crate::session::settings::{FileParam, file_param};
            let canon = match file_param(&k, &v) {
                FileParam::Unknown => {
                    return Err(internal(format!("unrecognized configuration parameter \"{k}\"")));
                }
                FileParam::Known { value: None, module: false, .. } => {
                    return Err(internal(format!("invalid value for parameter \"{k}\": \"{v}\"")));
                }
                FileParam::Known { canon, .. } => canon.to_string(),
                FileParam::Custom(lower) => lower,
            };
            match canon.as_str() {
                "max_prepared_transactions" => {
                    opts.max_prepared_transactions = v.parse().unwrap_or(0);
                    continue;
                }
                "shared_preload_libraries" => {
                    opts.shared_preload_libraries =
                        crate::session::settings::parse_list(&v).into_iter().filter(|l| !l.is_empty()).collect();
                    continue;
                }
                _ => argv.push((canon, v)),
            }
        }
        if opts.max_prepared_transactions > 0 {
            argv.push(("max_prepared_transactions".to_string(), opts.max_prepared_transactions.to_string()));
        } else if let Some(n) = conf.startup_value("max_prepared_transactions").and_then(|v| v.parse().ok()) {
            opts.max_prepared_transactions = n;
        }
        if !opts.shared_preload_libraries.is_empty() {
            argv.push(("shared_preload_libraries".to_string(), opts.shared_preload_libraries.join(",")));
        } else if let Some(v) = conf.startup_value("shared_preload_libraries") {
            opts.shared_preload_libraries =
                crate::session::settings::parse_list(v).into_iter().filter(|l| !l.is_empty()).collect();
        }
        let cache = BlockCache::new(opts.cache_bytes);
        // (The server-start parameters of replication: the command line's, else the
        // configuration files'.)
        let setting = |n: &str| {
            argv.iter().rev().find(|(k, _)| k == n).map(|(_, v)| v.clone()).or_else(|| conf.startup_value(n).map(|v| v.to_string()))
        };
        let wal_level = match setting("wal_level") {
            Some(v) => crate::repl::WalLevel::parse(&v)
                .ok_or_else(|| internal(format!("invalid value for parameter \"wal_level\": \"{v}\"")))?,
            None => crate::repl::WalLevel::Replica,
        };
        let count = |n: &str, d: usize| -> Result<usize> {
            match setting(n) {
                Some(v) => v.parse().map_err(|_| internal(format!("invalid value for parameter \"{n}\": \"{v}\""))),
                None => Ok(d),
            }
        };
        let slots = crate::repl::slot::Slots::open(Some(opts.data_dir.clone()), count("max_replication_slots", 10)?)?;
        if saved_stats.is_none() {
            slots.discard_stats();
        }
        // Each database's restored statistics, until it opens (those to look at for
        // autovacuum: `restored`).
        let mut kept = HashMap::new();
        let mut av_due = Vec::new();
        for (oid, mut s) in saved_stats.as_mut().map(|s| std::mem::take(&mut s.dbs)).unwrap_or_default() {
            if registry.databases.iter().any(|d| d.oid == oid) {
                if crate::exec::pgstat::restored(&mut s) {
                    av_due.push(oid);
                }
                kept.insert(oid, s);
            }
        }
        let max_wal_senders = count("max_wal_senders", 10)?;
        let proc_sizes = (count("max_connections", 100)?, count("autovacuum_worker_slots", 16)?);
        let procs = crate::txn::procs::Procs::new(proc_sizes.0, proc_sizes.1, count("max_worker_processes", 8)?, max_wal_senders);
        let track_commit_ts = match setting("track_commit_timestamp") {
            Some(v) => crate::session::settings::parse_bool(&v)
                .ok_or_else(|| internal("parameter \"track_commit_timestamp\" requires a Boolean value".to_string()))?,
            None => false,
        };
        let next_lsn = registry.next_lsn;
        let origins_dir = opts.data_dir.clone();
        let statements = match opts.shared_preload_libraries.iter().any(|l| l == "pg_stat_statements") {
            true => Some(crate::ext::pg_stat_statements::Store::new(
                crate::types::datetime::Clock::system().now(),
                count("pg_stat_statements.max", 5000)?,
            )),
            false => None,
        };
        // pgss_shmem_startup: what the last clean shutdown saved, the file removed (left alone
        // with pg_stat_statements.save off).
        let pgss_log = match &statements {
            Some(s) if setting("pg_stat_statements.save").and_then(|v| crate::session::settings::parse_bool(&v)).unwrap_or(true) => {
                crate::ext::pg_stat_statements::file::take(&opts.data_dir, s)
            }
            _ => None,
        };
        let engine = Arc::new_cyclic(|me: &Weak<Engine>| {
            let weak = me.clone();
            let oids = Arc::new(OidGen::new(registry.next_oid, move |n| {
                // (Nobody takes oids of an engine that is gone.)
                let Some(e) = weak.upgrade() else { return true };
                let mut r = e.registry.lock();
                r.next_oid = r.next_oid.max(n);
                let saved = e.save(&r);
                if let Err(err) = &saved {
                    warn!(error = %err, "saving the oid counter failed");
                }
                saved.is_ok()
            }));
            let weak = me.clone();
            let oldest_xid = registry.oldest_xid;
            let xids = Arc::new(crate::txn::xids::Xids::new(registry.next_xid, move |n| {
                if let Some(e) = weak.upgrade() {
                    let mut r = e.registry.lock();
                    r.next_xid = r.next_xid.max(n);
                    if let Err(err) = e.save(&r) {
                        warn!(error = %err, "saving the transaction id counter failed");
                    }
                }
            }).with_oldest(oldest_xid));
            let weak = me.clone();
            let twophase = Arc::new(crate::txn::twophase::TwoPhase::new(
                opts.max_prepared_transactions,
                move |db| {
                    if let Some(e) = weak.upgrade() {
                        let mut r = e.registry.lock();
                        if r.prepared_dbs.insert(db)
                            && let Err(err) = e.save(&r)
                        {
                            warn!(error = %err, "saving the registry failed");
                        }
                    }
                },
            ));
            let stats = crate::exec::pgstat::Fixed::starting_at(registry.wal_lsn);
            crate::exec::pgstat::restore(&mut stats.lock(), saved_stats.as_ref(), crate::types::datetime::Clock::system().now());
            let weak = me.clone();
            let wal = crate::repl::lsn::WalPos::new(next_lsn.max(registry.wal_lsn), move |n| {
                if let Some(e) = weak.upgrade() {
                    let mut r = e.registry.lock();
                    r.next_lsn = r.next_lsn.max(n);
                    if let Err(err) = e.save(&r) {
                        warn!(error = %err, "saving the WAL position failed");
                    }
                }
            });
            let repl = Arc::new(crate::repl::Repl::new(wal, slots, crate::repl::origin::Origins::open(Some(origins_dir)), wal_level, max_wal_senders).with_commit_ts(track_commit_ts));
            // One WAL position: the statistics' moves go to the change stream's counter.
            {
                let mut s = stats.lock();
                s.wal = Some(repl.wal.clone());
                s.start_lsn = s.wal_lsn();
            }
            Engine {
                opts,
                cache,
                stats,
                registry: Mutex::new(registry),
                open: Mutex::new(OpenDbs { kept, ..OpenDbs::default() }),
                unlogged_reset: Mutex::new(unlogged_reset),
                reopenable: Condvar::new(),
                shared_lock: Mutex::new(()),
                shared_objects: Default::default(),
                shared_acked: AtomicU64::new(0),
                shared_history: Mutex::new(Default::default()),
                oids,
                xids,
                twophase,
                repl,
                backends: Arc::new(Mutex::new(HashMap::new())),
                procs,
                proc_sizes,
                next_pid: AtomicI32::new(1000 + (std::process::id() as i32 % 1000) * 10),
                started: crate::types::datetime::Clock::system().now(),
                stopped: AtomicBool::new(false),
                refusing: AtomicBool::new(false),
                startup: Mutex::new(None),
                me: me.clone(),
                txn_spill_bytes: crate::storage::default_spill_bytes(),
                server_files,
                server_programs,
                statements,
                outbound,
                listen: std::sync::OnceLock::new(),
                conf,
                argv,
                workers: Arc::default(),
                autovacuum: Arc::new(crate::autovacuum::Launcher::new(me.clone())),
            }
        });
        engine.settle_change();
        engine.init_shared()?;
        if let Some(s) = &saved_stats {
            crate::sql::func::pubsub::restore_subscription_stats(&engine.oids, &s.subscriptions);
        }
        engine.repl.wal.persist_reserved();
        // (Never behind a position a slot has seen.)
        for s in engine.repl.slots.list() {
            engine.repl.wal.advance_to(s.data.confirmed_flush.max(s.data.restart_lsn));
        }
        // Databases with prepared transactions open now, so those are there (in
        // pg_prepared_xacts, holding their locks) from the start.
        let prepared: Vec<DbEntry> = {
            let r = engine.registry.lock();
            r.databases.iter().filter(|d| r.prepared_dbs.contains(&d.oid)).cloned().collect()
        };
        for e in &prepared {
            // (One with a transaction that can't be read stays shut alone. What it is, which database's and which ids it
            // has, is known, or the server doesn't start: nothing here could keep others off what it wrote.)
            if let Err(err) = engine.open_db(e) {
                if engine.twophase.why_shut(e.oid).is_none() {
                    return Err(err);
                }
                tracing::error!(database = %e.name, code = err.code, error = %err, "database stays closed");
            }
        }
        // (`Duration::MAX`: databases stay open, performance mode's; no thread to wake.)
        if engine.opts.idle_close != Duration::MAX {
            let weak = Arc::downgrade(&engine);
            let tick = (engine.opts.idle_close / 4)
                .clamp(Duration::from_millis(100), Duration::from_secs(10));
            std::thread::Builder::new()
                .name("roll-idle".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(tick);
                        let Some(e) = weak.upgrade() else { return };
                        if e.stopped.load(Ordering::Acquire) {
                            return;
                        }
                        e.close_idle(e.opts.idle_close);
                    }
                })
                .map_err(|e| internal(format!("spawn idle thread: {e}")))?;
        }
        engine
            .workers
            .start_launcher(&engine)
            .map_err(|e| internal(format!("spawn logical replication launcher: {e}")))?;
        engine
            .autovacuum
            .start()
            .map_err(|e| internal(format!("spawn autovacuum launcher: {e}")))?;
        for oid in av_due {
            crate::autovacuum::Hook::new(&engine.autovacuum, oid).note(std::time::Instant::now());
        }
        let resumed = engine.stats.lock().wal_lsn();
        *engine.startup.lock() = Some(StartupReport {
            crashed,
            last_time,
            redo_start,
            resumed,
            cpu: crate::autovacuum::thread_cpu(),
            elapsed: opening.elapsed(),
            stats_log,
            pgss_log,
        });
        Ok(engine)
    }

    /// The cluster's fixed-numbered statistics and WAL position.
    pub fn cluster_stats(&self) -> crate::exec::pgstat::ClusterStats {
        self.stats.clone()
    }

    /// How this start found the last server's end (None: not opened by `open`).
    pub fn startup_report(&self) -> Option<StartupReport> {
        self.startup.lock().clone()
    }

    /// Smart shutdown: new connections are refused ("the database system is shutting
    /// down") while the sessions there are run to their end.
    pub fn refuse_connections(&self) {
        self.refusing.store(true, Ordering::Release);
    }

    /// The shutdown under way waits no longer than `within` for its walsenders' clients.
    pub fn hurry_shutdown(&self, within: Duration) {
        self.repl.hurry(within);
    }

    pub fn refusing_connections(&self) -> bool {
        self.refusing.load(Ordering::Acquire)
    }

    /// Client backends connected (not the engine's own workers, nor walsenders).
    pub fn client_backends(&self) -> usize {
        self.backends.lock().values().filter(|b| b.activity.lock().backend_type.is_none()).count()
    }

    /// Immediate shutdown: `message` (quickdie's WARNING) goes to every client backend's
    /// client, whose connection then closes; the process exits next.
    /// The sockets of the client backends' clients (immediate shutdown: `server::quit_clients`).
    pub fn client_sockets(&self) -> Vec<Arc<TcpStream>> {
        self.backends
            .lock()
            .values()
            .filter_map(|b| b.socket.as_ref().map(|(s, _)| s.clone()))
            .collect()
    }

    /// Fast shutdown: every client backend's session ends ("terminating connection due to
    /// administrator command").
    pub fn terminate_client_backends(&self) {
        for b in self.backends.lock().values().filter(|b| b.activity.lock().backend_type.is_none()) {
            Self::terminate(b);
        }
    }

    /// Every database's subscriptions, as committed.
    pub fn subscriptions(&self) -> Vec<crate::catalog::Subscription> {
        let shared = self.registry.lock().shared.clone();
        shared.map(|s| s.subscriptions.values().cloned().collect()).unwrap_or_default()
    }

    /// The server is shutting down.
    pub fn is_stopping(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// WAL positions, slots and origins.
    pub fn repl_state(&self) -> Option<Arc<crate::repl::Repl>> {
        Some(self.repl.clone())
    }

    pub fn options(&self) -> &EngineOptions {
        &self.opts
    }

    fn arc(&self) -> Arc<Engine> {
        self.me.upgrade().expect("engine dropped")
    }

    fn entry_of(&self, oid: u32) -> Result<DbEntry> {
        let found = self.registry.lock().databases.iter().find(|d| d.oid == oid).cloned();
        found.ok_or_else(|| Error::new(code::INVALID_CATALOG_NAME, format!("database with OID {oid} does not exist")))
    }

    fn entry(&self, name: &str) -> Option<DbEntry> {
        self.registry
            .lock()
            .databases
            .iter()
            .find(|d| d.name == name)
            .cloned()
    }

    fn db_dir(&self, oid: u32) -> PathBuf {
        self.opts.data_dir.join("base").join(oid.to_string())
    }

    fn store_options(&self, oid: u32) -> StoreOptions {
        let backends = self.backends.clone();
        StoreOptions {
            memtable_bytes: self.opts.memtable_bytes,
            sync: self.opts.sync,
            cache: self.cache.clone(),
            txn_spill_bytes: self.txn_spill_bytes,
            reclaim: crate::storage::Reclaim {
                busy: Some(Arc::new(move || statement_running(&backends, oid))),
                ..Default::default()
            },
            ..StoreOptions::default()
        }
    }

    /// Database `entry`, if it is open; else this thread's turn to open it.
    fn claim_open(&self, entry: &DbEntry) -> Result<Claim<'_>> {
        {
            let mut open = self.open.lock();
            loop {
                // (`shutdown` says so, then takes what is open: nothing opens after that.)
                if self.is_stopping() {
                    return Err(Error::new(code::CANNOT_CONNECT_NOW, "the database system is shutting down").fatal());
                }
                if let Some(db) = open.dbs.get(&entry.oid) {
                    if !db.store.fenced() {
                        return Ok(Claim::Open(db.clone()));
                    }
                    // A fenced store must be replayed, even with idle closing
                    // disabled. Don't displace a session still winding down.
                    drop(open);
                    self.close_idle(Duration::MAX);
                    open = self.open.lock();
                    if open.dbs.get(&entry.oid).is_some_and(|db| db.store.fenced()) {
                        return Err(Error::crash_shutdown());
                    }
                    continue;
                }
                if !open.closing.contains(&entry.oid) && !open.opening.contains_key(&entry.oid) {
                    break;
                }
                self.reopenable.wait(&mut open);
            }
            hold_at(|| format!("claim {}", entry.name));
            // (It may have been dropped or renamed meanwhile.)
            if !self
                .registry
                .lock()
                .databases
                .iter()
                .any(|d| d.oid == entry.oid && d.name == entry.name)
            {
                return Err(Error::new(
                    code::INVALID_CATALOG_NAME,
                    format!("database \"{}\" does not exist", entry.name),
                )
                .fatal());
            }
            open.opening.insert(entry.oid, None);
        }
        let mine = Opening { engine: self, oid: entry.oid };
        // (Not tried again: its prepared transactions' ids run on as they are. Nor by those that waited for the opening that has
        // just failed, so it is asked after the wait; and not under `open`, which `SharedLocks::opened` takes under its own
        // lock, which `TwoPhase::hold_shared` takes under the list's.)
        if let Some(e) = self.twophase.why_shut(entry.oid) {
            return Err(e.fatal());
        }
        Ok(Claim::Mine(mine))
    }

    /// The open database for `entry`, opening (and on first use bootstrapping) it; once its
    /// store has finished closing, if it is closing. The open itself (its files read, its
    /// WAL replayed, its prepared transactions recovered) runs outside the lock, the
    /// database marked as being opened: a connection to it waits for that one open, and a
    /// connection to any other database doesn't. (PostgreSQL's backends start in their own
    /// database, never waiting for another's. The lock held through the open made every
    /// connection to the server wait for one database's recovery.)
    fn open_db(&self, entry: &DbEntry) -> Result<Arc<Database>> {
        let _opening = match self.claim_open(entry)? {
            Claim::Open(db) => return Ok(db),
            Claim::Mine(o) => o,
        };
        let db = self.open_closed(entry)?;
        self.settle_shared(&db)?;
        info!(database = %entry.name, "opened database");
        // (Open from here; `_opening` goes after it, and wakes those waiting.)
        hold_at(|| format!("opened {}", entry.name));
        self.shared_objects.opened(&db, || {
            hold_at(|| format!("publish {}", entry.name));
            db.published.store(true, Ordering::Release);
            self.open.lock().dbs.insert(entry.oid, db.clone());
        });
        hold_at(|| format!("published {}", entry.name));
        if self.twophase.in_database(entry.oid) > 0 {
            self.twophase.hold_shared(&db, &self.shared_objects);
        }
        self.twophase.settled(entry.oid);
        Ok(db)
    }

    /// The role change the last server was committing when it ended (`Registry::changing`) is
    /// settled before anything uses the registry's roles: its database is opened (`settle_shared`).
    /// One that can't be opened doesn't keep the others from their work: the server starts, and
    /// roles stay as they are until that database opens or is dropped. Nor does one whose opening
    /// ends the server: after two such starts the next leaves it closed.
    fn settle_change(&self) {
        let entry = {
            let mut r = self.registry.lock();
            let Some(c) = r.changing.as_mut() else { return };
            let (oid, tries) = (c.db, c.tries);
            c.tries += 1;
            let entry = r.databases.iter().find(|d| d.oid == oid).cloned();
            let Some(entry) = entry else {
                // (Dropped since: its change went with it.)
                r.changing = None;
                return;
            };
            if tries >= 2 {
                warn!(database = %entry.name, "not opened: the last {tries} starts ended while opening it, to settle the role change it was committing. No role can be changed until it is opened, or dropped");
                return;
            }
            if let Err(e) = self.save(&r) {
                warn!(error = %e, "saving the registry failed");
            }
            entry
        };
        if let Err(e) = self.open_db(&entry) {
            warn!(database = %entry.name, error = %e, "a role change was being committed in a database that doesn't open: no role can be changed until it does, or is dropped");
            let mut r = self.registry.lock();
            if let Some(c) = r.changing.as_mut() {
                c.tries = 0;
            }
            if let Err(e) = self.save(&r) {
                warn!(error = %e, "saving the registry failed");
            }
        }
    }

    /// A database just opened, which has no commit under way, with a copy of the cluster-wide
    /// catalogs ahead of the registry's, or another of the same version. It has a role change whose
    /// server ended before the registry had it.
    /// - The one the registry says was being made: the registry takes it, and the databases open
    ///   beside it do (a server that runs, whose noted database was repaired, or closed by a failed
    ///   sync). What else the transaction made, a table of the role it created, is in the database.
    ///   Only the very catalogs that were noted, by their hash: a damaged database's, taken for
    ///   their number, were every database's then, without a role to log in with. (Said of a
    ///   database that hasn't it: it wasn't committed.)
    /// - Another (of a build that didn't say): the copy is brought back to the registry's. The next
    ///   change, made in another database, took the version this one has. By the number alone this copy
    ///   then passed for up to date: it never took that change in, and its own next role change wrote
    ///   it away everywhere.
    ///
    /// (Under `shared_lock`, with the database still `opening`: nothing that holds that lock opens a
    /// database.)
    fn settle_shared(&self, db: &Arc<Database>) -> Result<()> {
        let cat = db.catalog();
        let stamp = cat.shared_stamp;
        let noted = {
            let r = self.registry.lock();
            let Some(shared) = r.shared.as_ref() else { return Ok(()) };
            let noted = r.changing.is_some_and(|c| c.db == db.oid);
            // (As it is nearly always: without the lock, which another database's role change holds
            // for its whole commit.)
            if !noted && (stamp.0 < r.shared_version || stamp == (r.shared_version, shared.hash())) {
                return Ok(());
            }
            noted
        };
        let _g = self.shared_lock.lock();
        if noted {
            let mut r = self.registry.lock();
            let (Some(Changing { version, hash, .. }), Some(shared)) = (r.changing.take(), r.shared.clone()) else { return Ok(()) };
            let new = SharedCatalog::extract(&cat, &r.databases.iter().map(|d| d.oid).collect());
            if version == r.shared_version + 1 && stamp == (version, hash) && new.hash() == hash {
                self.register(&mut r, &shared, new);
                self.save_settled(&r);
                drop(r);
                self.sync_open(Some(db.oid));
                self.shared_acked.fetch_max(version, Ordering::AcqRel);
                info!(database = %db.name, "took over the role change it had committed");
                return Ok(());
            }
            if stamp.0 >= version {
                warn!(database = %db.name, "its roles are not those of the change it was committing: the cluster's stay as they were");
            }
            self.save_settled(&r);
        }
        self.sync_locked(db)
    }

    /// The registry with a change settled, saved; if that fails, the next save has it, or the next
    /// start settles it again: the database opens all the same.
    fn save_settled(&self, r: &Registry) {
        if let Err(e) = self.save(r) {
            warn!(error = %e, "saving shared catalogs failed");
        }
    }

    /// `Cluster::commit_in` of a transaction whose catalog is `cat`.
    fn commit_changed(&self, txn: &mut Txn, cat: Arc<Catalog>) -> Result<u64> {
        // A transaction whose copy of the shared catalogs is current and unchanged commits
        // without the shared lock: racing DDL commits of databases' own objects
        // (`pg_restore -j`) took turns under it for the whole commit, WAL write and catalog
        // merge included. (A shared change committed meanwhile is published onto the
        // database's current catalog, which this commit's catalog is merged onto.)
        {
            let (version, has_shared, dbs) = {
                let r = self.registry.lock();
                (r.shared_version, r.shared.is_some(), r.databases.iter().map(|d| d.oid).collect::<BTreeSet<u32>>())
            };
            if !has_shared
                || (cat.shared_stamp.0 == version && SharedCatalog::extract(&cat, &dbs).hash() == cat.shared_stamp.1)
            {
                return txn.commit_in();
            }
        }
        let _g = self.shared_lock.lock();
        hold_at(|| "shared catalog commit".into());
        let (version, shared, dbs) = {
            let r = self.registry.lock();
            (
                r.shared_version,
                r.shared.clone(),
                r.databases.iter().map(|d| d.oid).collect::<BTreeSet<u32>>(),
            )
        };
        let Some(shared) = shared else {
            return txn.commit_in();
        };
        let mut mine = SharedCatalog::extract(&cat, &dbs);
        let changed = mine.hash() != cat.shared_stamp.1;
        let stale = cat.shared_stamp.0 != version;
        if stale {
            // Another database changed the shared catalogs since this transaction's DDL
            // started: keep their changes, and merge this one's into them.
            if changed {
                let base = self
                    .shared_history
                    .lock()
                    .iter()
                    .find(|h| h.0 == cat.shared_stamp.0)
                    .map(|h| h.1.clone())
                    // (The history starts with the process. A recovered prepared transaction
                    // brings the catalog its DDL started from.)
                    .or_else(|| {
                        let b = txn.catalog_base().filter(|b| b.shared_stamp == cat.shared_stamp)?;
                        Some(Arc::new(SharedCatalog::extract(&b, &dbs)))
                    });
                let merged = match base {
                    Some(b) => SharedCatalog::merged(&b, &mine, &shared),
                    None => Err(Error::new(code::SERIALIZATION_FAILURE, "could not serialize access due to concurrent update")),
                };
                mine = merged.inspect_err(|_| txn.refused())?;
            } else {
                let mut c: Catalog = (*cat).clone();
                shared.apply(&mut c, &dbs, version);
                txn.replace_catalog(c, true)?;
                return txn.commit_in();
            }
        } else if !changed {
            return txn.commit_in();
        }
        let mut c: Catalog = (*cat).clone();
        mine.apply(&mut c, &dbs, version + 1);
        txn.replace_catalog(c, stale)?;
        let (db, hash) = (txn.db.oid, mine.hash());
        // The registry says what is coming before the database commits it: killed in between, the
        // next start asks the database. (A role was lost there, and a table made with it was
        // left to an owner that isn't one.)
        let noted = {
            let mut r = self.registry.lock();
            Self::may_change(&r).and_then(|()| {
                r.changing = Some(Changing { db, version: version + 1, hash, tries: 0 });
                self.save(&r).inspect_err(|_| r.changing = None)
            })
        };
        if let Err(e) = noted {
            txn.refused();
            return Err(e);
        }
        hold_at(|| "role change its database hasn't committed".into());
        let ts = txn.commit_in().inspect_err(|e| {
            if e.uncertain_ts == 0 {
                self.registry.lock().changing = None;
            }
        })?;
        hold_at(|| "role change before the registry has it".into());
        {
            let mut r = self.registry.lock();
            self.register(&mut r, &shared, mine);
            // (Not written, the next start finds it as it was noted.)
            if let Err(e) = self.save(&r) {
                warn!(error = %e, "saving shared catalogs failed");
            }
        }
        self.sync_open(Some(db));
        // (Every open database has it: the client is told now.)
        self.shared_acked.fetch_max(version + 1, Ordering::AcqRel);
        Ok(ts)
    }

    /// The registry's cluster-wide catalogs, `was`, are now `new`, their next version: the one
    /// `changing` told of.
    fn register(&self, r: &mut Registry, was: &SharedCatalog, new: SharedCatalog) {
        // Databases record their owner by name.
        for (oid, role) in &new.roles {
            if let Some(old) = was.roles.get(oid).filter(|o| o.name != role.name) {
                for d in r.databases.iter_mut().filter(|d| d.owner == old.name) {
                    d.owner = role.name.clone();
                }
            }
        }
        // (What ALTER DATABASE changed is in their entries too: for connections, which read no
        // catalog, and older builds.)
        for (oid, a) in &new.databases {
            let Some(d) = r.databases.iter_mut().find(|d| d.oid == *oid) else { continue };
            if let Some(owner) = a.owner.and_then(|o| new.roles.get(&o)) {
                d.owner = owner.name.clone();
            }
            let was = d.options();
            d.set_options(DbOptions {
                is_template: a.is_template.unwrap_or(was.is_template),
                allow_connections: a.allow_connections.unwrap_or(was.allow_connections),
                conn_limit: a.conn_limit.unwrap_or(was.conn_limit),
            });
        }
        let new = Arc::new(new);
        r.shared = Some(new.clone());
        r.shared_version += 1;
        r.changing = None;
        self.remember(r.shared_version, new);
    }

    /// `may_change`, once the change being committed now, if any, is through; a note about database
    /// `but` aside. (The lock is let go before the caller does anything: DROP DATABASE ends sessions,
    /// and one may be committing a role change.)
    fn changeable(&self, but: Option<u32>) -> Result<()> {
        let _g = self.shared_lock.lock();
        let r = self.registry.lock();
        match r.changing {
            Some(c) if Some(c.db) == but => Ok(()),
            _ => Self::may_change(&r),
        }
    }

    /// Whether the cluster-wide catalogs can change (`shared_lock` held: without it a note is a
    /// commit's under way): not while it isn't known if the last change is in its database's WAL (a
    /// commit whose sync failed, or a database that doesn't open).
    fn may_change(r: &Registry) -> Result<()> {
        let Some(c) = r.changing else { return Ok(()) };
        let name = r.databases.iter().find(|d| d.oid == c.db).map_or("", |d| &d.name);
        Err(Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, "roles, their settings and databases cannot be changed now")
            .detail(format!("It is not known whether the last change, made in database \"{name}\", was committed."))
            .hint(format!("Connect to database \"{name}\" to settle it. If it cannot be opened, restore it or drop it.")))
    }

    /// `open_db`'s open of a database nobody has open (`OpenDbs::opening` says this thread
    /// opens it), without the open-databases lock.
    fn open_closed(&self, entry: &DbEntry) -> Result<Arc<Database>> {
        // CheckMyDatabase: its default collation must open (ICU rules may not).
        let locale = DbDefault::open(entry.locale()).map_err(Error::fatal)?;
        let db = self.open_store(entry)?;
        db.set_locale(Arc::new(locale));
        db.set_oids(self.oids.clone());
        db.set_xids(self.xids.clone());
        db.set_twophase(self.twophase.clone());
        // (Its counters go on from its last close's; from here `db_stats` reads them from
        // the database being opened.)
        {
            let mut open = self.open.lock();
            if let Some(kept) = open.kept.remove(&entry.oid) {
                *db.pgstat.lock() = kept;
            }
            open.opening.insert(entry.oid, Some(db.clone()));
        }
        {
            let mut s = db.pgstat.lock();
            s.fixed = self.stats.clone();
            s.av = Some(crate::autovacuum::Hook::new(&self.autovacuum, entry.oid));
        }
        db.set_repl(self.repl.clone());
        self.repl.attach(&db);
        // After a crash, unlogged relations come back empty (before prepared transactions
        // take their locks again).
        let mut reset = Vec::new();
        // Opening serializes retries. Keep the marker until prepared
        // recovery has also filtered its writes to the reset relations.
        if self.unlogged_reset.lock().contains(&entry.oid) {
            reset = db.reset_unlogged()?;
            if !reset.is_empty() {
                info!(database = %entry.name, relations = reset.len(), "reset unlogged relations");
            }
        }
        // Its prepared transactions, with their locks, before any session can see it (less
        // their writes to the relations just reset).
        if db.recover_prepared(&reset)? == 0 {
            let mut r = self.registry.lock();
            if r.prepared_dbs.remove(&entry.oid) {
                let _ = self.save(&r);
            }
        }
        #[cfg(test)]
        if FAIL_OPENINGS.lock().0 == entry.name {
            FAIL_OPENINGS.lock().1 += 1;
            db.store.fence();
            return Err(Error::crash_shutdown());
        }
        self.unlogged_reset.lock().remove(&entry.oid);
        // (The change stream's floors hold back for the prepared ones' ids, running now.)
        self.repl.opened(&db);
        // The models its last clean close kept (valid until the next one; dropped now if
        // there was none).
        crate::exec::sizing::kept::open(&db, &reset)?;
        crate::exec::sizing::kept::build_in_background(db.clone());
        Ok(db)
    }

    /// The first of it: the database's store and its catalog. Enough to read that, and for a database whose
    /// default collation doesn't open all there is.
    fn open_store(&self, entry: &DbEntry) -> Result<Arc<Database>> {
        hold_at(|| format!("open {}", entry.name));
        let store = Store::open(&self.db_dir(entry.oid), self.store_options(entry.oid))?;
        // Commits without session settings use the server's command line
        // over the current file layer (including SIGHUP changes).
        let weak = self.me.clone();
        let arg = |name| self.argv.iter().rev().find(|(k, _)| k == name)
            .and_then(|(_, v)| crate::session::settings::check_setting(name, v, true).ok()?.parse::<u32>().ok());
        let delay = arg("commit_delay");
        let siblings = arg("commit_siblings");
        let file_delay = self.conf.commit_delay.clone();
        let _ = store.server_delay.set(Box::new(move || {
            let micros = delay.unwrap_or_else(|| file_delay.load(Ordering::Relaxed));
            if micros == 0 {
                return 0;
            }
            let Some(engine) = weak.upgrade() else { return 0 };
            let minimum = siblings.unwrap_or_else(|| {
                engine.conf.loaded().values.get("commit_siblings").and_then(|v| v.value.parse().ok()).unwrap_or(5)
            });
            if minimum == 0 {
                return micros;
            }
            // Never wait on database open/close under the WAL sync lock.
            let Some(open) = engine.open.try_lock() else { return 0 };
            let dbs: Vec<_> = open.dbs.values().cloned().collect();
            drop(open);
            // An internal transaction can run inside a statement. As
            // with MyProc, skip that backend's own XID in this cluster.
            let me = crate::session::current::with_current(|ctx| {
                std::ptr::addr_eq(Arc::as_ptr(&ctx.sess.cluster), Arc::as_ptr(&engine))
                    .then_some(ctx.sess.lock_owner)
            }).flatten().unwrap_or(0);
            if Database::enough_siblings(&dbs, me, minimum) { micros } else { 0 }
        }));
        self.xids.recovered(entry.oid, store.visible_ts());
        let db = Database::open(&entry.name, entry.oid, store, &entry.owner)?;
        // Fence runs under storage locks. Do not take the backend table
        // there, and don't signal a later incarnation of the same database.
        let (instance, oid) = (db.instance, entry.oid);
        let backends = self.backends.clone();
        let weak = self.me.clone();
        let published = db.published.clone();
        let _ = db.store.on_fence.set(Box::new(move || {
            let (backends, weak, published) = (backends.clone(), weak.clone(), published.clone());
            if let Err(e) = std::thread::Builder::new().name("roll-fence".into()).spawn(move || {
                for b in backends.lock().values().filter(|b| b.instance == Some(instance)) {
                    Self::terminate(b);
                }
                // One that is sending to a client that doesn't read stays, and with it the database closed to
                // everybody. (SIGQUIT ends it in PostgreSQL. They have a moment to say why they go.)
                let left = || backends.lock().values().any(|b| b.instance == Some(instance));
                for _ in 0..50 {
                    if !left() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                for (s, _) in backends.lock().values().filter(|b| b.instance == Some(instance)).filter_map(|b| b.socket.as_ref()) {
                    let _ = s.shutdown(Shutdown::Both);
                }
                // (An opening that fails so, before it is published, is somebody's who tries again: `reopen_prepared`'s after
                // the failure before, or a login's.)
                if published.load(Ordering::Acquire) {
                    Self::reopen_prepared(&weak, oid);
                }
            }) {
                warn!(error = %e, "could not signal sessions after a storage failure");
            }
        }));
        Ok(db)
    }

    /// Database `oid`, closed by a failed sync, is opened again if transactions are prepared in it, or may be: as at the
    /// server's start, they are there without anybody's login. Sessions of the other databases wait for what they hold, and
    /// for one nobody knows is prepared they couldn't find out what for. (Tried until its sessions are gone, and less and
    /// less often while it doesn't open for another reason: a login tries too.)
    fn reopen_prepared(weak: &Weak<Engine>, oid: u32) {
        hold_at(|| "reopen prepared".into());
        let mut pause = Duration::from_millis(5);
        while let Some(engine) = weak.upgrade() {
            if engine.is_stopping() || !engine.twophase.waits_for(oid) || engine.twophase.why_shut(oid).is_some() {
                return;
            }
            match engine.entry_of(oid).and_then(|entry| engine.open_db(&entry)) {
                Ok(db) if !db.store.fenced() => return,
                Ok(_) => {}
                Err(e) if e.code == code::CRASH_SHUTDOWN => pause = Duration::from_millis(5),
                Err(e) => {
                    warn!(database = oid, error = %e, "not open again after a failed sync");
                    pause = (pause * 4).min(Duration::from_secs(10));
                }
            }
            drop(engine);
            std::thread::sleep(pause);
        }
    }

    /// Whether transactions of database `oid` are prepared is known, or isn't after 5 s (`reopen_prepared`).
    fn wait_settled(&self, oid: u32) {
        for _ in 0..250 {
            if !self.twophase.unsettled(oid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Database `oid` for an autovacuum worker: its name and the open database (opened if
    /// it was closed for being idle). None when it's gone or can't be connected to.
    pub(crate) fn autovacuum_database(&self, oid: u32) -> Option<(String, Arc<Database>)> {
        let entry = self.registry.lock().databases.iter().find(|d| d.oid == oid).cloned()?;
        if !entry.allow_connections || entry.options().is_invalid() {
            return None;
        }
        let db = self.open_db(&entry).ok()?;
        // (Its indexes are rebuilt at the next login, alone: a worker neither reads them before
        // nor holds a lock the rebuild would wait for.)
        if Self::needs_index_upgrade(&db) || Self::needs_names(&db) {
            return None;
        }
        Some((entry.name, db))
    }

    /// The autovacuum launcher (tests read its counters).
    pub fn autovacuum(&self) -> &crate::autovacuum::Launcher {
        &self.autovacuum
    }

    /// Whether `db` is (still) the open instance of its database.
    fn is_open(&self, db: &Arc<Database>) -> bool {
        self.open
            .lock()
            .dbs
            .get(&db.oid)
            .is_some_and(|d| Arc::ptr_eq(d, db))
    }

    /// First start: take the cluster-wide catalogs from `postgres` and move the oid counter
    /// past every database's oids. Then give the bootstrap superuser the configured password
    /// if it has none yet.
    fn init_shared(&self) -> Result<()> {
        if self.registry.lock().shared.is_none() {
            let entries = self.registry.lock().databases.clone();
            let mut floor = 0;
            let mut base = None;
            for e in &entries {
                let db = self.open_db(e)?;
                let c = db.catalog();
                floor = floor.max(c.next_oid);
                if e.name == "postgres" {
                    base = Some(SharedCatalog::extract(&c, &self.database_oids()));
                }
            }
            self.oids.take(floor, 0);
            let mut r = self.registry.lock();
            r.next_oid = r.next_oid.max(floor);
            r.shared = Some(Arc::new(base.unwrap_or_else(|| {
                SharedCatalog::extract(&Catalog::bootstrap(&self.opts.superuser), &BTreeSet::new())
            })));
            r.shared_version = 1;
            self.save(&r)?;
        }
        {
            let r = self.registry.lock();
            if let Some(s) = &r.shared {
                self.remember(r.shared_version, s.clone());
            }
            // (What the last server wrote was acknowledged, or may have been.)
            self.shared_acked.fetch_max(r.shared_version, Ordering::AcqRel);
        }
        let Some(pw) = &self.opts.password else {
            return Ok(());
        };
        let superuser = self.opts.superuser.clone();
        let pw = pw.clone();
        if let Err(e) = Self::may_change(&self.registry.lock()) {
            warn!(error = %e, "--password isn't set");
            return Ok(());
        }
        self.publish(|s| {
            if let Some(r) = s
                .roles
                .values_mut()
                .find(|r| r.name == superuser && r.password.is_none())
            {
                r.password = Some(crate::auth::hash_password(&pw));
                return true;
            }
            false
        })
    }

    fn database_oids(&self) -> BTreeSet<u32> {
        self.registry
            .lock()
            .databases
            .iter()
            .map(|d| d.oid)
            .collect()
    }

    /// Change the cluster-wide catalogs outside a transaction (`f` returns whether it changed
    /// anything) and bring every open database up to date.
    fn publish(&self, f: impl FnOnce(&mut SharedCatalog) -> bool) -> Result<()> {
        let _g = self.shared_lock.lock();
        {
            let mut r = self.registry.lock();
            let mut s = r.shared.as_deref().cloned().unwrap_or_default();
            if !f(&mut s) {
                return Ok(());
            }
            Self::may_change(&r)?;
            let s = Arc::new(s);
            r.shared = Some(s.clone());
            r.shared_version += 1;
            self.remember(r.shared_version, s);
            self.save(&r)?;
        }
        self.sync_open(None);
        self.shared_acked.fetch_max(self.registry.lock().shared_version, Ordering::AcqRel);
        Ok(())
    }

    fn remember(&self, version: u64, s: Arc<SharedCatalog>) {
        let mut h = self.shared_history.lock();
        if h.len() >= 64 {
            h.pop_front();
        }
        h.push_back((version, s));
    }

    /// Bring every open database but `except` up to date with the cluster-wide catalogs
    /// (`shared_lock` held).
    fn sync_open(&self, except: Option<u32>) {
        let dbs: Vec<Arc<Database>> = self
            .open
            .lock()
            .dbs
            .iter()
            .filter(|(oid, _)| Some(**oid) != except)
            .map(|(_, d)| d.clone())
            .collect();
        for db in dbs {
            if let Err(e) = self.sync_locked(&db) {
                warn!(database = %db.name, error = %e, "updating shared catalogs failed");
            }
        }
    }

    /// Bring `db`'s copy of the cluster-wide catalogs up to date for a new connection: it
    /// must have every change whose commit has returned (a role a client was told exists
    /// can log in), and needs none still committing. Its copy has them when it is at least
    /// as new as `shared_acked`, which is so for a database that was open through those
    /// commits: each brings every open database up to date before it returns. No lock then.
    /// (PostgreSQL's backends read pg_authid and pg_database under their snapshot and wait
    /// for no one's commit. Taking `shared_lock` here made every connection, to any
    /// database, wait out the commit holding it: its WAL fsync, the registry's and one per
    /// open database.) Behind it, a database opened after changes made while it was closed,
    /// or one a commit could not bring up to date: under the lock, as those commits are.
    fn ensure_synced(&self, db: &Arc<Database>) -> Result<()> {
        if db.catalog().shared_stamp.0 >= self.shared_acked.load(Ordering::Acquire) {
            return Ok(());
        }
        let _g = self.shared_lock.lock();
        self.sync_locked(db)
    }

    fn sync_locked(&self, db: &Arc<Database>) -> Result<()> {
        let (version, shared, dbs) = {
            let r = self.registry.lock();
            (
                r.shared_version,
                r.shared.clone(),
                r.databases.iter().map(|d| d.oid).collect::<BTreeSet<u32>>(),
            )
        };
        let Some(shared) = shared else { return Ok(()) };
        let stamp = (version, shared.hash());
        for _ in 0..20 {
            let cur = db.catalog();
            if cur.shared_stamp == stamp {
                return Ok(());
            }
            let mut c: Catalog = (*cur).clone();
            shared.apply(&mut c, &dbs, version);
            hold_at(|| format!("shared catalogs of {}", db.name));
            let mut txn = db.begin(
                Isolation::ReadCommitted,
                false,
                Arc::new(AtomicBool::new(false)),
            );
            txn.publish = true;
            txn.set_catalog_from(c, &cur)?;
            match txn.commit() {
                Ok(_) => return Ok(()),
                Err(e) if e.code == code::SERIALIZATION_FAILURE => continue,
                Err(e) => return Err(e),
            }
        }
        Err(internal(format!(
            "could not update the shared catalogs of database \"{}\"",
            db.name
        )))
    }

    /// Roles for authenticating to `dbname`: its own catalog, or `postgres`'s when it doesn't
    /// exist or takes no connections (so a wrong database name, or template0, is reported
    /// only after authentication, and template0 isn't opened for it).
    pub fn auth_catalog(&self, dbname: &str) -> Result<Arc<Catalog>> {
        let entry = self
            .entry(dbname)
            .filter(|e| e.allow_connections && !e.options().is_invalid())
            .or_else(|| self.entry("postgres"))
            .ok_or_else(|| internal("no postgres database"))?;
        loop {
            let db = self.open_db(&entry)?;
            match self.ensure_synced(&db) {
                Ok(()) => return Ok(db.catalog()),
                // Closed meanwhile (DROP / RENAME / template copy): open it again.
                Err(_) if !self.is_open(&db) => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Allocate a backend id and a cancel key of `key_len` bytes for a new connection.
    pub fn register_backend(
        &self,
        socket: Option<(Arc<TcpStream>, Arc<AtomicBool>)>,
        client: Option<std::net::SocketAddr>,
        key_len: usize,
    ) -> (i32, CancelKey, Arc<AtomicBool>) {
        let pid = self.next_pid.fetch_add(1, Ordering::Relaxed);
        let key = CancelKey::random(key_len);
        let terminated = Arc::new(AtomicBool::new(false));
        let activity = Activity {
            pid,
            client_addr: client.map(|p| p.ip().to_string()),
            client_port: client.map(|p| p.port()),
            backend_start: crate::types::datetime::Clock::system().now(),
            state: "starting".into(),
            ..Activity::default()
        };
        self.backends.lock().insert(
            pid,
            Backend {
                key,
                database: 0,
                instance: None,
                cancel: None,
                socket,
                terminated: terminated.clone(),
                reads: Default::default(),
                activity: Arc::new(Mutex::new(activity)),
                proc: None,
            },
        );
        (pid, key, terminated)
    }

    /// InitProcess for backend `pid`: a proc array slot of `kind`, its startup transaction
    /// begun (`Engine::connect` ends it).
    pub fn assign_proc(&self, pid: i32, kind: crate::txn::procs::ProcKind) -> Arc<crate::txn::procs::Proc> {
        let p = self.procs.assign(kind, pid);
        if let Some(b) = self.backends.lock().get_mut(&pid) {
            b.activity.lock().proc_number = Some(p.number());
            b.proc = Some(p.clone());
        }
        p
    }

    pub fn unregister_backend(&self, pid: i32) {
        self.backends.lock().remove(&pid);
    }

    /// Start a session on `dbname` as `user`.
    pub fn connect(
        &self,
        pid: i32,
        dbname: &str,
        user: &str,
        application_name: &str,
    ) -> Result<Session> {
        let entry = self.entry(dbname).ok_or_else(|| {
            Error::new(
                code::INVALID_CATALOG_NAME,
                format!("database \"{dbname}\" does not exist"),
            )
            .fatal()
        })?;
        // InitPostgres, then CheckMyDatabase.
        if entry.options().is_invalid() {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                format!("cannot connect to invalid database \"{dbname}\""),
            )
            .hint("Use DROP DATABASE to drop invalid databases.")
            .fatal());
        }
        if !entry.allow_connections {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                format!("database \"{dbname}\" is not currently accepting connections"),
            )
            .fatal());
        }
        // Create the session under the lock so the database can't be closed between the
        // check that it is still open and the session count going up; its roles must be up
        // to date first (which can't happen under that lock). (The idle closer leaves a
        // database alone while this holds it; DROP / RENAME / a template copy don't, and
        // then the steps may fail on the closed store: it is opened again, or reported gone.)
        let session = loop {
            let db = self.open_db(&entry)?;
            let ready = self
                .ensure_synced(&db)
                // (First: the others read definitions.)
                .and_then(|_| self.upgrade_names(&db))
                .and_then(|_| self.upgrade_index_keys(&db))
                .and_then(|_| self.upgrade_storage(&db))
                .and_then(|_| self.repair_tids(&db))
                .and_then(|_| self.part_trigger_oids(&db))
                .and_then(|_| Self::tell_upgrade(&db));
            let open = self.open.lock();
            if !open.dbs.get(&entry.oid).is_some_and(|d| Arc::ptr_eq(d, &db)) {
                continue;
            }
            ready?;
            break Session::new(SessionState::new(db, self.arc(), user, pid));
        };
        let (others, db_others) = {
            let b = self.backends.lock();
            let others = b
                .iter()
                .filter(|(p, b)| **p != pid && b.activity.lock().user == user)
                .count();
            let db_others = b
                .iter()
                .filter(|(p, b)| **p != pid && b.database == entry.oid && b.activity.lock().backend_type.is_none())
                .count();
            (others, db_others)
        };
        let mut session = session;
        self.settle_slot(&mut session, pid, true);
        session.login(dbname, others, Some((entry.conn_limit, db_others)))?;
        // (InitPostgres's transaction commits.)
        session.state.proc.end();
        // CheckMyDatabase: a collation version other than the provider's.
        if let Some(w) = entry.locale().version_warning(dbname) {
            session.notices.push(w);
        }
        if let Some(b) = self.backends.lock().get_mut(&pid) {
            // Register under the same lock as the fence's walk, or
            // reject a login that would otherwise miss that walk.
            if session.state.db.store.fenced() {
                return Err(Error::crash_shutdown());
            }
            b.database = entry.oid;
            b.instance = Some(session.state.db.instance);
            b.cancel = Some(session.cancel.clone());
            let mut a = b.activity.lock();
            a.progress = Some(session.state.progress.clone());
            a.database = dbname.to_string();
            a.user = user.to_string();
            a.application_name = application_name.to_string();
            a.state = "idle".into();
            a.state_change = Some(crate::types::datetime::Clock::system().now());
        }
        Ok(session)
    }

    /// Backend `pid`'s pg_stat_activity entry: its server loop updates it per message under
    /// the entry's own lock (PgBackendStatus's per-backend slot), not the backends table's.
    pub fn activity_slot(&self, pid: i32) -> Option<ActivitySlot> {
        self.backends.lock().get(&pid).map(|b| b.activity.clone())
    }

    /// Update what pg_stat_activity shows for a backend.
    pub fn set_activity(&self, pid: i32, f: impl FnOnce(&mut Activity)) {
        if let Some(b) = self.backends.lock().get_mut(&pid) {
            f(&mut b.activity.lock());
        }
    }

    /// A CancelRequest connection's work: cancel, then wait (briefly) for the backend to act
    /// on it before the connection closes. Postgres's request is a signal the backend
    /// handles at once, while the process that took the request is still exiting, so the
    /// canceled statement's error mostly reaches its client before the request's connection
    /// closes (18.6, 200 cancels of a sleeping statement: 189 with protocol 3.0, 199 with
    /// 3.2; 0.3 ms after it in the others), and clients lean on that order (Postgrex closes
    /// its connection once the cancel's closes, and reads the error first). Acted on: the
    /// backend read its next message (the flag cleared), or no longer runs a statement. The
    /// wait is `CANCEL_WAIT` at most: PostgreSQL waits for nothing, and a statement that
    /// doesn't see the cancel keeps PQcancel (psql's Ctrl-C) no longer than that.
    /// (SendCancelRequest: the key matches in length and bytes.)
    pub fn cancel_request(&self, pid: i32, key: &[u8]) {
        // (Signalled under the lock, with what the backend was doing and how many messages
        // it had read: the request is acted on once it reads its next one.)
        let reads = match self.backends.lock().get(&pid) {
            Some(b) if b.key.len > 0 && b.key.bytes() == key => {
                let Some(c) = b.cancel.as_ref() else { return };
                c.store(true, Ordering::Relaxed);
                crate::txn::locks::interrupt(c);
                if !matches!(b.activity.lock().state.as_str(), "active" | "fastpath function call") {
                    return;
                }
                b.reads.clone()
            }
            _ => return,
        };
        let seen = reads.load(Ordering::Acquire);
        let until = std::time::Instant::now() + CANCEL_WAIT;
        while reads.load(Ordering::Acquire) == seen
            && std::time::Instant::now() < until
            && self.backends.lock().contains_key(&pid)
        {
            std::thread::sleep(std::time::Duration::from_micros(500));
        }
    }

    /// The count of messages backend `pid` has started reading (`cancel_request` waits for
    /// it to move: what the canceled statement said is out by then).
    pub fn read_counter(&self, pid: i32) -> Option<Arc<AtomicU64>> {
        self.backends.lock().get(&pid).map(|b| b.reads.clone())
    }

    fn terminate(b: &Backend) {
        b.terminated.store(true, Ordering::SeqCst);
        if let Some(c) = &b.cancel {
            c.store(true, Ordering::Relaxed);
            crate::txn::locks::interrupt(c);
        }
        // A read waiting for the client wakes when the socket's reading side shuts; only that
        // one: once the session's FIN is out, input to a socket with its reading side shut
        // makes the kernel reset the connection, and the client can lose its end to the reset.
        // (The reader sets its flag before it reads `terminated`, set above before this load:
        // one of the two sees the other.)
        if let Some((s, reading)) = &b.socket
            && reading.load(Ordering::SeqCst)
        {
            let _ = s.shutdown(Shutdown::Read);
        }
    }

    fn sessions_on(&self, oid: u32, except: Option<i32>) -> Vec<i32> {
        self.backends
            .lock()
            .iter()
            .filter(|(pid, b)| b.database == oid && Some(**pid) != except)
            .map(|(pid, _)| *pid)
            .collect()
    }

    /// Close databases nobody has used for `idle`.
    pub fn close_idle(&self, idle: Duration) {
        // What a failed sync closed goes with its prepared transactions, which only a login can finish: they hold it
        // until it is open again with those its store has (`TwoPhase::recovered`), and so may who waits for one. (How many
        // they are is asked once its sessions are gone, as they stay so many then; not under `open`, which is taken
        // under their list's lock.)
        let failed: Vec<u64> = {
            let open = self.open.lock();
            open.dbs.values().filter(|db| db.store.fenced() && db.sessions.load(Ordering::Acquire) == 0).map(|db| db.instance).collect()
        };
        let prepared: Vec<(u64, usize)> = failed.into_iter().map(|i| (i, self.twophase.holding(i))).collect();
        let closing: Vec<(Arc<Database>, Closing<'_>)> = {
            let mut open = self.open.lock();
            let ids: Vec<u32> = open
                .dbs
                .iter()
                .filter(|(_, db)| {
                    let failed = prepared.iter().find(|p| p.0 == db.instance);
                    let waiters = db.waited_from.lock();
                    let known = failed.map_or(0, |p| p.1 + *waiters);
                    // Held by nothing but this map (and those): no session, nor a login, a
                    // catalog sync or another database's statement working with it (each
                    // holds it; a new hold needs this lock).
                    Arc::strong_count(db) == 1 + known
                        && db.sessions.load(Ordering::Acquire) == 0
                        && (failed.is_some() || db.idle_for() >= idle)
                })
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter()
                .filter_map(|id| {
                    let db = open.dbs.remove(&id)?;
                    open.closing.insert(id);
                    open.kept.insert(id, std::mem::take(&mut *db.pgstat.lock()));
                    Some((db, Closing { engine: self, oid: id }))
                })
                .collect()
        };
        for (db, _closing) in closing {
            hold_at(|| format!("closing {}", db.name));
            if !db.store.fenced() {
                crate::exec::sizing::persist_estimates(&db);
                if let Err(e) = db.persist_sequences() {
                    warn!(database = %db.name, error = %e, "saving sequence positions failed");
                }
                self.keep_models(&db, None);
            }
            crate::exec::sizing::packed::closed(&db);
            match db.store.close() {
                Ok(()) => info!(database = %db.name, "closed idle database"),
                Err(e) => warn!(database = %db.name, error = %e, "closing idle database failed"),
            }
        }
    }

    /// Whether index `ix` of `t` keeps an entry a row in storage (`scan::stores_entries`, from
    /// the catalog): a scan of any other method reads the rows and their values.
    fn stores_entries(t: &crate::catalog::Table, ix: &crate::catalog::Index) -> bool {
        use crate::catalog::{ConstraintKind, IndexKey};
        ix.id != 0
            && match ix.method.as_str() {
                "btree" | "hash" => true,
                "spgist" => {
                    ix.columns.len() == 1
                        && match ix.columns[0].key {
                            IndexKey::Column(i) => t.columns.get(i).is_some_and(|c| matches!(c.ty, crate::types::DataType::Point)),
                            IndexKey::Expr(_) => true,
                        }
                }
                "gist" => t.constraints.iter().any(|c| {
                    c.kind.index() == Some(ix.oid)
                        && matches!(&c.kind, ConstraintKind::Exclusion { ops, .. } if ops.first().is_some_and(|o| o.operator().rsplit('.').next() == Some("=")))
                }),
                _ => false,
            }
    }

    /// Whether index `ix` of `t` has entries of another form or order than this build gives them, as far
    /// as its columns say it (an expression's type: `keeps_its_entries`).
    fn rekeyed(cat: &Catalog, t: &crate::catalog::Table, ix: &crate::catalog::Index, from: u32) -> bool {
        let colls = crate::sql::binder::column_key_colls(cat, t, ix);
        let nulls = from < 1 && ix.columns.iter().any(|c| c.nulls_first != c.desc);
        let collated = from < 2 && !colls.is_empty();
        let composite = from < 3 && colls.iter().flatten().any(|k| k.coll.fields.is_some());
        let bpchar = from < 4 && colls.iter().flatten().any(crate::storage::keys::KeyColl::trims_only);
        let ordered = from < 5
            && ix.columns.iter().any(|c| match c.key {
                crate::catalog::IndexKey::Column(k) => t.columns.get(k).is_some_and(|c| {
                    // (GiST's entries aren't in an order: an enum's have its label.)
                    crate::types::collation::rekeyed(cat, &c.ty) && !(ix.method == "gist" && matches!(c.ty, crate::types::DataType::Enum(..)))
                }),
                crate::catalog::IndexKey::Expr(_) => false,
            });
        let gist = from < 6 && ix.method == "gist" && !colls.is_empty();
        nulls || collated || composite || bpchar || ordered || gist
    }

    /// Whether the entries index `oid` had before the upgrade from format `from` are those this build
    /// would make: an entry is its key values and its row's key, none of the key types' form changed,
    /// and nothing its expressions or its predicate compare inside compares otherwise than before (a
    /// row left out by the predicate then belongs in now). No, where the types can't be told.
    fn keeps_its_entries(s: &mut Session, db: &Arc<Database>, oid: u32, from: u32) -> bool {
        use crate::sql::expr::Expr;
        use crate::types::DataType as T;
        let cat = db.catalog();
        let Some(ix) = cat.index(oid).cloned() else { return false };
        let Some(t) = cat.index_table(ix.table) else { return false };
        // (Strings and bpchar values an expression makes changed with formats 2 to 4.)
        if from < 4 || (from < 8 && Self::by_made_class(&cat, &t, &ix)) || Self::rekeyed(&cat, &t, &ix, from) || Self::recollated(&cat, from) || (Self::results_recollated(&cat, from) && Self::asks_functions(&cat, &ix)) || cat.recollated.get(&oid) == Some(&Doubt::Own) {
            return false;
        }
        let recollated = cat.recollated.get(&oid).is_some_and(|d| *d != Doubt::Called);
        let rekeyed = |ty: &T| crate::types::collation::rekeyed(&cat, ty) || matches!(ty, T::Record | T::Unknown);
        // (An enum, a jsonb and a bpchar by themselves always compared right; only their keys changed.)
        let reordered = |ty: &T| !matches!(ty, T::Enum(..) | T::Jsonb | T::Bpchar(_)) && rekeyed(ty);
        let settled = |e: &Expr| {
            // (The list of an `= ANY` is no array that is compared: its elements are.)
            let mut lists = Vec::new();
            e.walk(&mut |x| {
                if let Expr::ArrayOp { right, .. } = x
                    && right.ty().elem().is_some_and(|ty| !reordered(ty) && !matches!(ty, T::Array(_)))
                {
                    right.walk(&mut |y| {
                        if y.ty() == right.ty() {
                            lists.push(std::ptr::from_ref(y));
                        }
                    });
                }
            });
            let mut ok = true;
            e.walk(&mut |x| {
                ok &= from >= 5 || lists.contains(&std::ptr::from_ref(x)) || !reordered(&x.ty());
                ok &= !(recollated && matches!(x, Expr::Collate(_, c, _) if crate::types::collation::identity_oid(c).is_some()));
            });
            ok
        };
        s.apply_begin();
        let kept = s.apply_step(|ctx| {
            let (keys, predicate) = crate::session::maintain::as_owner(ctx, t.owner, |ctx| {
                crate::sql::binder::Binder::new(ctx, Vec::new()).index_as_written(&t, &ix)
            })?;
            Ok((from >= 5 || !keys.iter().any(|k| rekeyed(&k.ty()))) && keys.iter().chain(&predicate).all(settled))
        });
        let done = s.apply_commit();
        done.is_ok() && kept.is_ok_and(|k| k)
    }

    /// The indexes whose entries changed since index key format `from`: format 1, those with a
    /// column whose NULLS FIRST / LAST isn't its direction's default; format 2, those keyed under
    /// a collation that doesn't sort by bytes; format 3, those with composite keys whose fields
    /// are under such collations; format 4, those with a bpchar key under a collation that sorts
    /// by bytes (its trailing spaces dropped from the key, `KeyColl::trims_only`); format 5, those
    /// with a column whose type `collation::rekeyed` names, and every partial index and every one
    /// with an expression: what those compare inside isn't known, and it can build a nested
    /// value of any column, whose order and equality changed. Each with its oid.
    ///
    /// Every index of the catalog is asked, whatever its relation: a table's, a partition's, a
    /// materialized view's (`Catalog::index_table`; nothing else has one). A partitioned table's
    /// has no entries, a temporary one's are gone.
    ///
    /// And those the upgrade of the collations' names left in doubt (`Catalog::recollated`).
    fn reencoded_indexes(cat: &Catalog, from: u32) -> Vec<(String, u32)> {
        let mut out = Vec::new();
        let results = Self::results_recollated(cat, from);
        for ix in cat.indexes.values() {
            let Some(t) = cat.index_table(ix.table) else {
                warn!(index = %ix.name, relation = ix.table, "an index of no known relation is left as it is");
                continue;
            };
            let schema = cat.schema_name(t.schema);
            if t.partkey.is_some()
                || schema.starts_with("pg_temp")
                || schema.starts_with("pg_toast_temp")
                || !Self::stores_entries(&t, ix)
            {
                continue;
            }
            let computed = ix.predicate.is_some() || ix.columns.iter().any(|c| matches!(c.key, crate::catalog::IndexKey::Expr(_)));
            if (from < 5 && computed)
                || (computed && Self::recollated(cat, from))
                || (computed && results && Self::asks_functions(cat, ix))
                || (from < 8 && Self::by_made_class(cat, &t, ix))
                || Self::rekeyed(cat, &t, ix, from)
                || cat.recollated.contains_key(&ix.oid)
            {
                out.push((
                    format!("{}.{}", crate::catalog::quote_ident(schema), crate::catalog::quote_ident(&ix.name)),
                    ix.oid,
                ));
            }
        }
        out
    }

    /// Whether expressions kept their value under one collation before the upgrade from format `from` and have another now
    /// (format 6: a simple CASE's comparisons, a SQL function's parameters), as far as the catalog says it: one that isn't
    /// the bytes' own is in use somewhere, the database's default, a column's, a domain's, or named in a function.
    pub(crate) fn recollated(cat: &Catalog, from: u32) -> bool {
        let other = |c: &Option<String>| c.as_deref().is_some_and(|c| !matches!(c, "C" | "POSIX" | "ucs_basic" | "default"));
        let named = |s: &str| s.as_bytes().windows(7).any(|w| w.eq_ignore_ascii_case(b"collate"));
        from < 6
            && (cat.db_locale.as_ref().is_some_and(|d| !d.collation.bytewise())
                || !cat.collations.is_empty()
                || cat.tables.values().any(|t| {
                    t.columns.iter().any(|c| other(&c.collation) || c.generated.as_ref().is_some_and(|d| named(d.text())))
                })
                || cat.domains.values().any(|d| other(&d.collation))
                || cat.composites.values().any(|c| !c.collations.is_empty())
                || cat.functions.values().any(|f| named(&f.body))
                || cat.indexes.values().any(|ix| {
                    ix.predicate.as_ref().is_some_and(|d| named(d.text()))
                        || ix.columns.iter().any(|c| matches!(&c.key, crate::catalog::IndexKey::Expr(e) if named(e.text())))
                }))
    }

    /// Whether a function's result may have another collation since the upgrade from format `from` (formats 7 and 8), so that what compares it
    /// inside an expression, or in another function's body, compares otherwise. Always where the default doesn't sort by bytes: a `name`
    /// brings "C" with it, which nobody has to write down. Else where one that doesn't is written down somewhere, a domain's, a
    /// column's, in a function, a view or an index. (Without any, every result compares as before.)
    fn results_recollated(cat: &Catalog, from: u32) -> bool {
        let other = |c: &str| !matches!(c, "default" | "C" | "POSIX" | "ucs_basic");
        let of = |c: &Option<String>| c.as_deref().is_some_and(other);
        let named = |s: &str| s.as_bytes().windows(7).any(|w| w.eq_ignore_ascii_case(b"collate"));
        from < 8
            && (cat.db_locale.as_ref().is_some_and(|d| !d.collation.bytewise())
                || cat.domains.values().any(|d| of(&d.collation))
                || cat.functions.values().any(|f| {
                    of(&f.ret_domain.and_then(|d| cat.typcollation(d))) || named(&f.body) || f.defaults.iter().flatten().any(|d| named(d.text()))
                })
                || cat.views.values().any(|v| named(v.query.text()))
                || cat.composites.values().any(|c| c.collations.values().any(|c| other(c)))
                || cat.tables.values().any(|t| t.columns.iter().any(|c| of(&c.collation)))
                || cat.indexes.values().any(|ix| Self::computes(ix).any(|d| named(d.text()))))
    }

    /// Whether index `ix` of `t` is by a made operator class over strings, or over what holds some, whose entries builds before format 8
    /// (a371-118) made otherwise or didn't look at enough: one over the types' own comparison functions (`Catalog::class_keys`), which is
    /// keyed as the type's own class is now and was by the bytes; and a unique one by a user's function, which told equal keys by it under
    /// the database's collation instead of the key's and may have let two in that are one.
    fn by_made_class(cat: &Catalog, t: &crate::catalog::Table, ix: &crate::catalog::Index) -> bool {
        use crate::catalog::userobj::ClassKeys;
        let strings = |ty: &crate::types::DataType| ty.collatable() || crate::types::collation::for_type(cat, ty).is_some();
        ix.method == "btree"
            && ix.columns.iter().any(|c| {
                cat.opclasses.get(&c.opclass).is_some_and(|o| ix.unique || ix.primary || !o.default && cat.class_keys(c.opclass) != ClassKeys::Bytes)
                    && match c.key {
                        crate::catalog::IndexKey::Column(i) => t.columns.get(i).is_none_or(|c| strings(&c.ty)),
                        crate::catalog::IndexKey::Expr(_) => true,
                    }
            })
    }

    /// The expressions of index `ix`, and its predicate.
    fn computes(ix: &crate::catalog::Index) -> impl Iterator<Item = &crate::catalog::Def> {
        let keys = ix.columns.iter().filter_map(|c| match &c.key {
            crate::catalog::IndexKey::Expr(e) => Some(e),
            crate::catalog::IndexKey::Column(_) => None,
        });
        keys.chain(&ix.predicate)
    }

    /// Whether an expression or the predicate of `ix` compares otherwise since formats 7 and 8 where `results_recollated` says some do.
    fn asks_functions(cat: &Catalog, ix: &crate::catalog::Index) -> bool {
        Self::computes(ix).any(|d| Self::asks_function(cat, d))
    }

    /// Whether `d` calls a function whose result's collation counts: one that returns a domain with a collation of its own, or one in
    /// SQL or PL/pgSQL, whose body may call such a one. (C code compares as it always did.) Or one with a DEFAULT, in any language: that
    /// had a say in the call's collation where the call leaves it out. Or a built-in that compares and didn't take the call's collation:
    /// an operator's function by its name (`text_lt`), or a user's LANGUAGE internal one. Or if it names a range type that is asked for an
    /// element by its bounds' order now. Yes, where what is called isn't known.
    pub(crate) fn asks_function(cat: &Catalog, d: &crate::catalog::Def) -> bool {
        use crate::catalog::depend;
        let counts = |oid: u32| {
            cat.functions.get(&oid).is_none_or(|f| {
                matches!(f.language.as_str(), "sql" | "plpgsql" | "internal") || f.ret_domain.is_some_and(|d| cat.typcollation(d).is_some()) || f.defaults.iter().any(Option::is_some)
            })
        };
        // (`elem <@ range` with a constant range went by the class where that isn't the subtype's own, and goes by the order its bounds are in now.)
        let by_class = |r: &crate::catalog::RangeDef| r.subtype_opclass.is_some() && r.coll_def.as_ref().is_none_or(|d| d.name != "C");
        let by_name = || {
            let mut words = Vec::new();
            crate::catalog::relindex::words_in(d.text(), &mut words);
            words.iter().any(|w| crate::sql::func::opfuncs::recollated_by_name(w))
        };
        !d.uses.is_made()
            || d.uses.is_broken()
            || d.uses.objects().any(|(class, oid)| match class {
                depend::PROC => counts(oid),
                // (A user's operator over a built-in function calls that by its name.)
                depend::OPERATOR => cat.operators.get(&oid).is_none_or(|o| o.func < crate::catalog::FIRST_USER_OID || counts(o.func)),
                depend::TYPE => cat.ranges.values().any(|r| (r.oid == oid || r.array_oid == oid || r.multi_oid == oid || r.multi_array_oid == oid) && by_class(r)),
                _ => false,
            })
            || by_name()
    }

    /// Stored generated columns whose own expression compares under a collation as `recollated` ones do now (a simple CASE,
    /// width_bucket, a call of a SQL function, one of what formats 7 and 8 changed, `asks_function`): named in a warning. Their values stay as they are, right or not: a value may be old
    /// on purpose (a function it was computed by was replaced since, a setting it read was another), as PostgreSQL keeps it.
    fn warn_of_generated(db: &Database, from: u32) {
        use pg_query::NodeEnum as N;
        let cat = db.catalog();
        let results = Self::results_recollated(&cat, from);
        if !Self::recollated(&cat, from) && !results {
            return;
        }
        let compares = |n: &pg_query::protobuf::Node| match n.node.as_ref() {
            Some(N::CaseExpr(c)) => c.arg.is_some() && from < 6,
            Some(N::FuncCall(c)) => crate::sql::binder::ast::names(&c.funcname)
                .last()
                .is_some_and(|f| (f == "width_bucket" && from < 6) || cat.functions_named(f).any(|f| f.language == "sql" || (results && (f.language == "plpgsql" || f.ret_domain.is_some())))),
            _ => false,
        };
        let asks = |e: &str| match crate::sql::scs::quietly(|| crate::sql::parse::parse(&format!("SELECT {e}"))) {
            Ok(s) => s.iter().filter_map(|r| r.stmt.as_deref()).any(|n| crate::sql::nodewalk::any(n, &mut |n| compares(n))),
            Err(_) => false,
        };
        for t in cat.tables.values().filter(|t| t.partkey.is_none() && !cat.schema_name(t.schema).starts_with("pg_temp")) {
            let stored = t.columns.iter().filter(|c| !c.dropped && !c.virtual_gen && c.generated.as_ref().is_some_and(|d| asks(d.text()) || (results && Self::asks_function(&cat, d))));
            let columns: Vec<&str> = stored.map(|c| c.name.as_str()).collect();
            if !columns.is_empty() {
                let name = format!("{}.{}", crate::catalog::quote_ident(cat.schema_name(t.schema)), crate::catalog::quote_ident(&t.name));
                warn!(database = %db.name, table = %name, columns = ?columns, "stored generated columns are left as they are: builds before may have computed them by comparing strings under another collation than their expressions do now. Rows written from now on have the new values; ALTER TABLE .. ALTER COLUMN .. SET EXPRESSION with the same expression computes the others again: every row's, those that are old on purpose too (a function or a setting was another then), and in every table that inherits the column");
            }
        }
    }

    /// EXCLUDE constraints and keys WITHOUT OVERLAPS of partitioned tables that a partition has no index for: builds before added them to
    /// the table alone, looked at no row there was, and check none that comes to such a partition. Named in a warning.
    fn warn_of_unchecked(db: &Database) {
        let cat = db.catalog();
        for t in cat.tables.values().filter(|t| t.partkey.is_some()) {
            for c in t.constraints.iter().filter(|c| matches!(c.kind, crate::catalog::ConstraintKind::Exclusion { .. })) {
                let Some(ix) = c.kind.index().and_then(|i| cat.indexes.get(&i)).filter(|i| i.valid) else { continue };
                let has = |p: &u32| cat.table(*p).is_some_and(|p| p.indexes.iter().any(|i| cat.indexes.get(i).is_some_and(|i| i.parent == ix.oid)));
                let without: Vec<&str> = cat.partitions(t.oid).iter().filter(|p| !has(p)).filter_map(|p| cat.table(*p)).map(|p| p.name.as_str()).collect();
                if !without.is_empty() {
                    let name = format!("{}.{}", crate::catalog::quote_ident(cat.schema_name(t.schema)), crate::catalog::quote_ident(&t.name));
                    warn!(database = %db.name, table = %name, constraint = %c.name, partitions = ?without, "a constraint isn't checked in partitions the table had when it was added: rows there may conflict. Drop it and add it again, which refuses while they do");
                }
            }
        }
    }

    /// The partitioned tables whose key index key format 5 changed the order of: it isn't as
    /// the values' bytes say (an enum's, a bpchar's, an array's, a range's, a composite's).
    fn reordered_partitions(cat: &Catalog) -> Vec<u32> {
        use crate::catalog::partition;
        cat.tables
            .values()
            .filter(|t| {
                let Some(key) = &t.partkey else { return false };
                // (A hash table's rows go by the labels' text: one renamed since is elsewhere.)
                if key.strategy == partition::PartStrategy::Hash {
                    return !cat.partition_old_order.contains(&t.oid) && key.cols.iter().any(|k| partition::holds_enum(&k.ty));
                }
                !cat.partition_old_order.contains(&t.oid)
                    && partition::key_collations(cat, t).iter().zip(&key.cols).any(|(c, k)| {
                        c.as_ref().is_some_and(|c| partition::comparator_fn(c).is_none())
                            && (!k.ty.collatable()
                                || matches!(k.ty, crate::types::DataType::Array(_) | crate::types::DataType::Bpchar(_)))
                    })
            })
            .map(|t| t.oid)
            .collect()
    }

    /// Whether `db` is still to be brought to this build's index key format: nothing but a login
    /// does that, and nothing else uses the database before.
    fn needs_index_upgrade(db: &Database) -> bool {
        let cat = db.catalog();
        cat.index_key_format < crate::storage::keys::INDEX_KEY_FORMAT || !cat.recollated.is_empty()
    }

    /// The database is closing cleanly: its tables' models are kept for its next open, GIN's with the last commits in them.
    /// Not after `until`.
    fn keep_models(&self, db: &Arc<Database>, until: Option<Instant>) {
        let mut s = self.internal_session(db);
        s.apply_begin();
        if let Err(e) = s.apply_step(crate::exec::sizing::amkeep::catch_up).and_then(|_| s.apply_commit()) {
            debug!(database = %db.name, error = %e.message, "GIN indexes' models aren't kept with the last commits");
        }
        drop(s);
        crate::exec::sizing::kept::persist(db, until);
    }

    /// An internal session on `db` as the bootstrap superuser, whatever it is called by now
    /// (another role may have its name from before).
    fn internal_session(&self, db: &Arc<Database>) -> Session {
        let name = db.catalog().roles.get(&crate::catalog::BOOTSTRAP_SUPERUSER_OID).map(|r| r.name.clone());
        let mut session = Session::new(SessionState::new(db.clone(), self.arc(), name.as_deref().unwrap_or(&self.opts.superuser), 0));
        // (Nothing is removed: the database may be one still to be upgraded.)
        self.settle_slot(&mut session, 0, false);
        session
    }

    /// `session` gets a proc array slot whose temporary schema is empty (`Session::own_schema_is_empty`, `remove`): those that
    /// aren't, where a former session's objects couldn't be removed, are held until there is one.
    fn settle_slot(&self, session: &mut Session, pid: i32, remove: bool) {
        let mut refused = Vec::new();
        while !session.own_schema_is_empty(remove) {
            let proc = session.state.proc.clone();
            // (Its startup transaction goes on in the other one.)
            proc.end();
            session.take_slot(self.assign_proc(pid, proc.kind()));
            refused.push(proc);
        }
    }

    /// One more thing for the report at the upgrade's end (`catalog::report`).
    fn tell(db: &Arc<Database>, class: Class, object: String, wrong: String, until: &str, mend: String) -> Result<()> {
        Self::change_catalog(db, "what the upgrade tells", |c| c.tell(class, object.clone(), wrong.clone(), until, mend.clone()))
    }

    /// `e`'s message for the log, unless it can hold a row's value: a function's RAISE, or an error of the data that quotes some.
    pub(crate) fn without_values(e: &Error) -> String {
        match &e.code[..2] {
            "P0" => (),
            "22" if e.message.contains('"') => (),
            _ => return e.message.to_string(),
        }
        format!("an error with SQLSTATE {}, whose text can hold a row's value and is shown to who uses it", e.code)
    }

    /// The upgrade of `db` has ended: all it had to tell, to the server's log (never the client's: whoever logs in first
    /// upgrades). The list is emptied after it is written: a crash between the two has it written twice.
    fn tell_upgrade(db: &Arc<Database>) -> Result<()> {
        if db.catalog().upgrade_report.is_empty() {
            return Ok(());
        }
        let _g = db.upgrading.lock();
        let cat = db.catalog();
        if cat.upgrade_report.is_empty() {
            return Ok(());
        }
        for line in crate::catalog::report::lines(&cat.upgrade_report) {
            warn!(database = %db.name, "{line}");
        }
        Self::change_catalog(db, "that the upgrade's report is written", |c| c.upgrade_report.clear())
    }

    /// Record `db`'s index key format.
    fn set_index_key_format(db: &Arc<Database>, format: u32) -> Result<()> {
        Self::change_catalog(db, "the index key format", |c| {
            c.index_key_format = format;
            c.index_keys_begun = false;
            c.index_keys_for = 0;
            c.recollated.clear();
        })
    }

    /// The prepared transactions of `db` its upgrade can't go past: they hold locks a rebuild
    /// would wait for without an end, and entries in the order before. All of them when there is
    /// something to rebuild or a partitioned table to look at, else those that made or changed
    /// objects themselves (an index among them has entries in the order before).
    fn prepared_in_the_way(db: &Arc<Database>) -> Vec<String> {
        let all = db.twophase().gids(db.oid, false);
        if all.is_empty() || !(Self::needs_index_upgrade(db) || Self::needs_names(db)) {
            return Vec::new();
        }
        // (An index one of them has to be built again for its collation's sake would wait for its locks.)
        if Self::needs_names(db) && (crate::catalog::old_defs::computes(&db.catalog()) || !crate::catalog::old_collations::in_doubt(&db.catalog()).is_empty()) {
            return all;
        }
        if !Self::needs_index_upgrade(db) {
            // (A definition one of them made has its names only, and there would be nobody to read them.)
            return db.twophase().gids(db.oid, true);
        }
        let cat = db.catalog();
        let from = cat.index_key_format;
        match !Self::reencoded_indexes(&cat, from).is_empty() || (from < 5 && !Self::reordered_partitions(&cat).is_empty()) || (from < 8 && !crate::catalog::partition::reordered_by_class(&cat).is_empty()) {
            true => all,
            false => db.twophase().gids(db.oid, true),
        }
    }

    /// A login in a database whose upgrade prepared transactions stand in the way of is refused,
    /// naming them, with nothing written: the build before has to finish them. It opens every
    /// database that has prepared transactions as it starts (as this one did: they are all open),
    /// and wouldn't start with one among them it can't read. So while one of them is refused,
    /// none of them is upgraded, and one that has none any more leaves the list of them
    /// (`Registry::prepared_dbs`) before its upgrade writes anything.
    fn refuse_prepared(&self, db: &Arc<Database>) -> Result<()> {
        if db.twophase().in_database(db.oid) == 0 {
            let mut r = self.registry.lock();
            if r.prepared_dbs.remove(&db.oid) {
                self.save(&r)?;
            }
            return Ok(());
        }
        let open: Vec<Arc<Database>> = self.open.lock().dbs.values().filter(|d| d.oid != db.oid).cloned().collect();
        let Some((of, gids)) = std::iter::once(db).chain(&open).find_map(|d| {
            let gids = Self::prepared_in_the_way(d);
            (!gids.is_empty()).then(|| (d.name.clone(), gids))
        }) else {
            return Ok(());
        };
        let list = gids.iter().map(|g| format!("\"{g}\"")).collect::<Vec<_>>().join(", ");
        warn!(database = %db.name, of = %of, prepared = %list, "the database can't be upgraded while these transactions are prepared");
        let whose = if of == db.name { "it".into() } else { format!("database \"{of}\"") };
        Err(Error::new(
            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
            format!("database \"{}\" can't be upgraded while {whose} has prepared transactions: {list}", db.name),
        )
        .detail("This build stores index entries and definitions differently; what a prepared transaction wrote is as the build before stored it.")
        .hint("Start the previous build on this data directory, finish them there with COMMIT PREPARED or ROLLBACK PREPARED, then start this build again.")
        .fatal())
    }

    /// The session the upgrade rebuilds indexes in: none of what a role or a database sets for
    /// its sessions ends or changes a rebuild, no event trigger runs, and no lock is waited for
    /// without an end (nothing else uses the database, so none should be).
    fn upgrade_session(&self, db: &Arc<Database>) -> Result<Session> {
        let mut s = self.internal_session(db);
        s.state.upkeep.set(true);
        s.query(
            "SET statement_timeout = 0; SET lock_timeout = '10s'; SET transaction_timeout = 0; SET idle_in_transaction_session_timeout = 0; \
             SET default_transaction_read_only = off; SET default_transaction_isolation = 'read committed'; SET event_triggers = off",
        )?;
        Ok(s)
    }

    /// Whether `e` says something of the server's state, not of the index: the upgrade stops
    /// there and the next login goes on with it. (No room on disk, an I/O error, a shutdown, a
    /// lock not had.) An error a function raised is the index's, whatever its code, or an index
    /// whose expression says `disk_full` would keep everybody out; but once the server stops, any is its.
    fn passing(&self, e: &Error) -> bool {
        let state = matches!(&e.code[..2], "53" | "57" | "58" | "40") || e.code == code::LOCK_NOT_AVAILABLE;
        state && (e.context.is_none() || self.is_stopping())
    }

    /// A database from before the current index key format: rebuild the indexes whose keys
    /// it changed, then record the format (once, before its first session).
    ///
    /// The first commit marks every one of them INVALID and the catalog as this build's format;
    /// each rebuild is a commit of its own, the format the last. One that ends half way goes on
    /// at the next login. An index that can't be rebuilt stays INVALID, with a warning.
    fn upgrade_index_keys(&self, db: &Arc<Database>) -> Result<()> {
        if !Self::needs_index_upgrade(db) {
            return Ok(());
        }
        let _g = db.upgrading.lock();
        if !Self::needs_index_upgrade(db) {
            return Ok(());
        }
        let cat = db.catalog();
        let from = cat.index_key_format;
        let mut names = Self::reencoded_indexes(&cat, from);
        // (An upgrade that ended half way: what it made valid since its first commit, which made
        // all of them INVALID, has the new keys.)
        // (Begun for these very keys, not by a build before for its own, which made valid what is of an older format here:
        // that one's rebuilds are done again.)
        if cat.index_keys_begun && cat.index_keys_for == crate::storage::keys::INDEX_KEY_FORMAT {
            names.retain(|(_, oid)| cat.index(*oid).is_some_and(|ix| !ix.valid));
        }
        self.refuse_prepared(db)?;
        drop(cat);
        // (Before anything is written: a session that can't be had leaves the database to the
        // build before.)
        drop(self.upgrade_session(db)?);
        // (INVALID: nobody reads or keeps up entries with the keys before until a REINDEX has built
        // them again. Marked before the session starts: it reads the catalog it began with.)
        Self::change_catalog(db, "the start of the index key upgrade", |c| {
            c.catalog_format = crate::catalog::persist::CATALOG_FORMAT;
            c.index_keys_begun = true;
            c.index_keys_for = crate::storage::keys::INDEX_KEY_FORMAT;
            crate::catalog::old_defs::compared_before(c, from);
            names.iter().for_each(|(_, oid)| Self::to_rebuild(c, *oid));
        })?;
        if !names.is_empty() {
            info!(database = %db.name, indexes = names.len(), "rebuilding indexes for the current key format: logins wait until it is done");
            let mut said = Instant::now();
            let mut s = self.upgrade_session(db)?;
            let (mut left, mut kept) = (0, 0);
            for (done, (n, oid)) in names.iter().enumerate() {
                if said.elapsed() >= Duration::from_secs(5) {
                    said = Instant::now();
                    info!(database = %db.name, index = %n, "rebuilding index {} of {}", done + 1, names.len());
                }
                if done == INDEX_UPGRADE_STOP.load(Ordering::Relaxed) {
                    return Err(internal("the index key upgrade was stopped"));
                }
                match s.query(&format!("REINDEX INDEX {n}")) {
                    Ok(_) => {}
                    Err(e) if self.passing(&e) => return Err(e),
                    // The index is left INVALID, as PostgreSQL leaves one a build failed for, and
                    // the database opens.
                    Err(e) => {
                        let cat = db.catalog();
                        let was = cat.unbuilt_indexes.get(oid).map(String::as_str);
                        let duplicates = matches!(e.code, code::UNIQUE_VIOLATION | code::EXCLUSION_VIOLATION);
                        // Its old entries, which the failed build gave back, are as good as they were.
                        if was == Some(NOT_REBUILT) && !duplicates && Self::keeps_its_entries(&mut s, db, *oid, from) {
                            Self::change_catalog(db, "an index kept as it was", |c| {
                                c.unbuilt_indexes.remove(oid);
                                if let Some(ix) = c.index(*oid).map(|ix| (**ix).clone()) {
                                    c.put_index(crate::catalog::Index { valid: true, not_ready: false, dead: false, ..ix });
                                }
                            })?;
                            Self::tell(db, Class::Known, format!("index {n}"), format!("index kept as it was: it could not be built again: {}", Self::without_values(&e)), "", format!("only if a function it calls compares enums or char(n) values inside an array, a row or a range: mend what the error says ({FIND_NAMES}), then REINDEX INDEX {n}"))?;
                            kept += 1;
                            continue;
                        }
                        left += 1;
                        let enforces = was.is_some() && Self::enforces(&cat, *oid);
                        // Its rows may be equal under the new keys (written before the format: bpchar
                        // values but for trailing spaces, jsonb 1 and 1.0). It is built with them and
                        // kept up, so that no further duplicate gets in.
                        let built = enforces && duplicates && {
                            match crate::session::ddl::building_unchecked(|| s.query(&format!("REINDEX INDEX {n}"))) {
                                Err(e) if self.passing(&e) => return Err(e),
                                r => r.is_ok(),
                            }
                        };
                        if !built {
                            Self::change_catalog(db, "why an index could not be rebuilt", |c| {
                                match enforces {
                                    true => c.unbuilt_indexes.insert(*oid, e.message.clone()),
                                    false => c.unbuilt_indexes.remove(oid),
                                };
                            })?;
                        }
                        let constraint = cat.index(*oid).and_then(|ix| cat.table(ix.table)?.constraints.iter().find(|c| c.kind.index() == Some(*oid)));
                        let what = constraint.map_or_else(|| "the index".to_string(), |c| format!("constraint {}", crate::catalog::quote_ident(&c.name)));
                        // (Rows that conflict are the owner's to delete: nothing is wrong with a function or a search_path. Which they
                        // are the REINDEX says: a row's values aren't for the log.)
                        let conflict = format!("the table holds rows that conflict under {what} as it compares now, written by a build that took them for different. REINDEX INDEX {n} says which: delete the ones the detail names, all but one, until it is built");
                        let (until, mend) = match (built, enforces) {
                            (true, _) => ("no query reads it, but new duplicates are refused", conflict),
                            (_, true) if duplicates => ("new rows it would have to check are refused", format!("{conflict}, or drop it")),
                            _ if duplicates => ("no query reads it", conflict),
                            (_, true) => ("new rows it would have to check are refused", format!("mend what the error says ({FIND_NAMES}), then REINDEX INDEX {n}, or drop it")),
                            _ => ("no query reads it", format!("mend what the error says ({FIND_NAMES}), then REINDEX INDEX {n}")),
                        };
                        let table = cat.index(*oid).and_then(|ix| cat.index_table(ix.table)).map_or_else(String::new, |t| format!("{}.{}", crate::catalog::quote_ident(cat.schema_name(t.schema)), crate::catalog::quote_ident(&t.name)));
                        let wrong = match built {
                            true => "index left INVALID: it holds rows whose keys are equal now".to_string(),
                            false => format!("index left INVALID: {}", Self::without_values(&e)),
                        };
                        Self::tell(db, Class::Unenforced, format!("index {n} of table {table}"), wrong, until, mend)?;
                    }
                }
            }
            info!(database = %db.name, indexes = names.len() - left - kept, kept, invalid = left, "rebuilt indexes for the current key format");
        }
        self.validate_again(db)?;
        self.tell_of_settings(db)?;
        self.tell_of_literals(db)?;
        self.check_partition_order(db, from)?;
        Self::warn_of_generated(db, from);
        if from < 6 {
            Self::warn_of_unchecked(db);
        }
        Self::set_index_key_format(db, crate::storage::keys::INDEX_KEY_FORMAT)
    }

    /// What converts a constant by a setting and was taken for immutable (`old_defs::by_a_setting`): tables that no dump saves, and
    /// indexes that no query uses any more.
    fn tell_of_settings(&self, db: &Arc<Database>) -> Result<()> {
        use crate::sql::binder::{Binder, only_looking, place::Place};
        let cat = db.catalog();
        let kept = |t: &crate::catalog::Table| !cat.schema_name(t.schema).starts_with("pg_temp");
        let tables: Vec<_> = cat.tables.values().filter(|t| kept(t)).filter(|t| t.partkey.is_some() || t.columns.iter().any(|c| c.generated.is_some())).cloned().collect();
        let indexes: Vec<_> = cat.indexes.values().filter(|ix| Self::computes(ix).next().is_some()).filter_map(|ix| Some((ix.clone(), cat.index_table(ix.table).filter(|t| kept(t))?))).collect();
        if tables.is_empty() && indexes.is_empty() {
            return Ok(());
        }
        let mut s = self.upgrade_session(db)?;
        s.apply_begin();
        let found = s.apply_step(|ctx| {
            let of: Vec<_> = tables.iter().filter_map(|t| crate::catalog::old_defs::by_a_setting(&cat, t, ctx).map(|f| (t.clone(), f))).collect();
            let by = only_looking(|| {
                let mut b = Binder::new(ctx, Vec::new());
                let mut any = |t: &Arc<crate::catalog::Table>, ix: &crate::catalog::Index| Self::computes(ix).any(|d| b.bind_def_at(Place::Key(t), d).is_ok_and(|e| e.converts_by_a_setting()));
                indexes.iter().filter(|(ix, t)| any(t, ix)).map(|(ix, _)| ix.clone()).collect::<Vec<_>>()
            });
            Ok((of, by))
        });
        s.apply_commit()?;
        let (of, by) = found?;
        let name = |schema: u32, name: &str| format!("{}.{}", crate::catalog::quote_ident(cat.schema_name(schema)), crate::catalog::quote_ident(name));
        for (t, (what, mend)) in of {
            Self::tell(db, Class::Unenforced, format!("table {}", name(t.schema, &t.name)), format!("{what} converts a constant by a setting, which isn't immutable"), crate::catalog::old_defs::NONE_OF_ITS_ROWS_BY_A_SETTING, mend)?;
        }
        for ix in by {
            let t = cat.index_table(ix.table).map_or(0, |t| t.schema);
            Self::tell(db, Class::Known, format!("index {}", name(t, &ix.name)), "it converts a constant by a setting, which isn't immutable: no query uses it, and a restored dump doesn't have it".into(), "", "make it again with the converted value itself, or drop it".into())?;
        }
        Ok(())
    }

    /// What is stored, fails when it is computed and is refused when a dump is restored (`old_defs::refused_anew`).
    fn tell_of_literals(&self, db: &Arc<Database>) -> Result<()> {
        let cat = db.catalog();
        if cat.no_field_domains() {
            return Ok(());
        }
        let mut s = self.upgrade_session(db)?;
        s.apply_begin();
        let found = s.apply_step(|ctx| Ok(crate::sql::binder::only_looking(|| crate::catalog::old_defs::refused_anew(&cat, ctx))));
        s.apply_commit()?;
        for (object, why, until) in found? {
            Self::tell(db, Class::Refused, object, format!("a literal in it is no value of its type ({why}), which an older version didn't look at when it was made"), until, "make it again with a value that is allowed, before the next dump".into())?;
        }
        Ok(())
    }

    /// `results_recollated` for a catalog of a build before (`old_defs::settled`): or where a definition whose rows are looked at
    /// names a collation, a CHECK, a generated column, a partition key.
    pub(crate) fn results_compare_anew(cat: &Catalog) -> bool {
        use crate::catalog::ConstraintKind;
        let named = |d: &crate::catalog::Def| d.text().as_bytes().windows(7).any(|w| w.eq_ignore_ascii_case(b"collate"));
        Self::results_recollated(cat, 0)
            || cat.domains.values().any(|d| d.checks.iter().any(|c| named(&c.1)))
            || cat.tables.values().any(|t| {
                t.constraints.iter().any(|c| matches!(&c.kind, ConstraintKind::Check { expr, .. } if named(expr)))
                    || t.columns.iter().any(|c| c.generated.as_ref().is_some_and(named))
                    || t.partkey.iter().flat_map(|k| &k.cols).any(|k| k.collation.is_some() || k.expr.as_ref().is_some_and(named))
            })
    }

    /// The CHECKs the upgrade of the definitions left NOT VALID, because a literal in them could have been another value in
    /// the sessions that wrote the rows (`Catalog::recollated`): valid again if the rows agree with what it is taken to say.
    /// (Read as the table's owner, whose functions they may call: an ALTER TABLE .. VALIDATE of this session's would run them as
    /// a superuser.)
    fn validate_again(&self, db: &Arc<Database>) -> Result<()> {
        use crate::catalog::ConstraintKind;
        let cat = db.catalog();
        let doubted = |c: &crate::catalog::Constraint| !c.validated && cat.recollated.contains_key(&c.oid);
        let mut hold = std::collections::BTreeSet::new();
        let mut held = std::collections::BTreeSet::new();
        let mut s = None;
        let mut unsaved = std::collections::BTreeSet::new();
        for t in cat.tables.values() {
            let look: Vec<&crate::catalog::Constraint> = t.constraints.iter().filter(|c| doubted(c) && matches!(c.kind, ConstraintKind::Check { .. } | ConstraintKind::NotNull { .. })).collect();
            let anew = |c: &crate::catalog::Column| !c.dropped && c.generated.as_ref().is_some_and(|d| !d.uses.is_broken()) && !c.virtual_gen && cat.recollated.contains_key(&c.def_oid);
            if look.is_empty() && !t.columns.iter().any(anew) {
                continue;
            }
            let s = match &mut s {
                Some(s) => s,
                none => none.insert(self.upgrade_session(db)?),
            };
            s.apply_begin();
            let found = s.apply_step(|ctx| crate::session::maintain::as_owner(ctx, t.owner, |ctx| crate::exec::dml::restored(t, &look, ctx)));
            s.apply_commit()?;
            let mut found = match found {
                Ok(found) => found,
                Err(e) if self.passing(&e) => return Err(e),
                Err(e) => crate::exec::dml::Restored { unread: look.iter().map(|c| (c.oid, e.clone())).collect(), ..Default::default() },
            };
            let table = format!("{}.{}", crate::catalog::quote_ident(cat.schema_name(t.schema)), crate::catalog::quote_ident(&t.name));
            for c in look {
                let object = format!("constraint {} of table {table}", crate::catalog::quote_ident(&c.name));
                let why = match (found.broken.remove(&c.oid), found.unread.remove(&c.oid)) {
                    (Some(None), _) => "a row breaks it".to_string(),
                    (Some(Some(e)), _) => format!("it fails for a row: {}", Self::without_values(&e)),
                    (None, Some(e)) if cat.recollated.get(&c.oid) == Some(&Doubt::Called) => {
                        Self::tell(db, Class::Known, object, format!("constraint taken to hold as before: its rows could not be looked at, because a function it calls fails without a session's search_path: {}", Self::without_values(&e)), "", String::new())?;
                        hold.insert(c.oid);
                        continue;
                    }
                    (None, Some(e)) => format!("its rows could not be looked at: {}", Self::without_values(&e)),
                    (None, None) => {
                        hold.insert(c.oid);
                        continue;
                    }
                };
                Self::tell(
                    db,
                    Class::Unenforced,
                    object,
                    format!("constraint left NOT VALID: {why}, as a literal, a collation or a function in it, or a generated column it reads, is taken now"),
                    "new rows are checked, those from before may break it",
                    format!("mend the rows, then ALTER TABLE {table} VALIDATE CONSTRAINT {}, or make the constraint again", crate::catalog::quote_ident(&c.name)),
                )?;
            }
            if let Some((column, e)) = found.lost {
                unsaved.insert(t.oid);
                Self::tell(
                    db,
                    Class::Refused,
                    format!("column {} of table {table}", crate::catalog::quote_ident(&column)),
                    format!("what it is computed from fails for a row now: {}", Self::without_values(&e)),
                    crate::catalog::old_defs::NONE_OF_ITS_ROWS,
                    format!("mend the rows or the function, or ALTER TABLE {table} ALTER COLUMN {} SET EXPRESSION AS (..), or DROP EXPRESSION, which keeps the values", crate::catalog::quote_ident(&column)),
                )?;
            }
        }
        for d in cat.domains.values().filter(|d| !d.invalid.is_empty()) {
            for (name, check) in d.checks.iter().filter(|c| d.invalid.contains(&c.0) && !c.1.uses.is_broken()) {
                // (As `old_defs` has it: by its own oid, or the domain's where an old catalog gave it none.)
                let oid = d.con_oids.iter().find(|c| c.0 == *name).map_or(d.oid, |c| c.1);
                if !cat.recollated.contains_key(&oid) {
                    continue;
                }
                let s = match &mut s {
                    Some(s) => s,
                    none => none.insert(self.upgrade_session(db)?),
                };
                s.apply_begin();
                let breaks = s.apply_step(|ctx| crate::session::maintain::as_owner(ctx, d.owner, |ctx| crate::exec::dml::breaks_domain_check(d, check, ctx)));
                s.apply_commit()?;
                let why = match &breaks {
                    Ok(false) => {
                        held.insert((d.oid, name.clone()));
                        continue;
                    }
                    Ok(true) => "a stored value breaks it".to_string(),
                    Err(e) if self.passing(e) => return Err(e.clone()),
                    Err(e) if cat.recollated.get(&oid) == Some(&Doubt::Called) && crate::exec::dml::finds_no_name(e) => {
                        let object = format!("constraint {} of domain {}.{}", crate::catalog::quote_ident(name), crate::catalog::quote_ident(cat.schema_name(d.schema)), crate::catalog::quote_ident(&d.name));
                        Self::tell(db, Class::Known, object, format!("constraint taken to hold as before: its values could not be looked at, because a function it calls fails without a session's search_path: {}", Self::without_values(e)), "", String::new())?;
                        held.insert((d.oid, name.clone()));
                        continue;
                    }
                    Err(e) => Self::without_values(e),
                };
                let (domain, name) = (format!("{}.{}", crate::catalog::quote_ident(cat.schema_name(d.schema)), crate::catalog::quote_ident(&d.name)), crate::catalog::quote_ident(name));
                Self::tell(
                    db,
                    Class::Unenforced,
                    format!("constraint {name} of domain {domain}"),
                    format!("constraint left NOT VALID: {why}, as a literal, a collation or a function in it is taken now"),
                    "new values are checked, those from before may break it",
                    match cat.columns_of_domain(d) {
                        Ok(_) => format!("mend the values, then ALTER DOMAIN {domain} VALIDATE CONSTRAINT {name}, or make the constraint again"),
                        // (Nor does an ALTER DOMAIN .. ADD there: who drops it only gets it back NOT VALID.)
                        Err(_) => "mend the values. The constraint stays NOT VALID, in a restored dump too, as long as a column has the domain inside an array, a range or a composite type, where ALTER DOMAIN .. VALIDATE doesn't look: don't drop it".to_string(),
                    },
                )?;
            }
        }
        // (A table's is no more valid than those that partitions and children have from it: a restored dump's ATTACH PARTITION
        // refuses one that isn't valid under one that is.)
        let left = |t: &crate::catalog::Table| t.constraints.iter().filter(|c| !c.validated && !hold.contains(&c.oid)).filter_map(|c| match &c.kind {
            ConstraintKind::Check { expr, .. } if cat.recollated.contains_key(&c.oid) || expr.uses.is_broken() => Some((t.oid, c.name.clone())),
            _ => None,
        }).collect::<Vec<_>>();
        let mut below: Vec<(u32, String)> = cat.tables.values().flat_map(|t| left(t)).collect();
        let mut fall = std::collections::BTreeSet::new();
        while let Some((oid, name)) = below.pop() {
            for t in cat.tables.get(&oid).into_iter().flat_map(|t| &t.inherits).filter_map(|p| cat.tables.get(p)) {
                let of = |c: &&crate::catalog::Constraint| c.name == name && matches!(c.kind, ConstraintKind::Check { no_inherit: false, .. });
                let Some(c) = t.constraints.iter().find(of).filter(|c| c.validated || hold.contains(&c.oid)) else { continue };
                if fall.insert(c.oid) {
                    let table = format!("{}.{}", crate::catalog::quote_ident(cat.schema_name(t.schema)), crate::catalog::quote_ident(&t.name));
                    let name = crate::catalog::quote_ident(&c.name);
                    Self::tell(
                        db,
                        Class::Unenforced,
                        format!("constraint {name} of table {table}"),
                        "constraint left NOT VALID: that of a partition or a child is, whose rows it speaks for too".into(),
                        "new rows are checked, those from before may break it",
                        format!("mend those rows, then ALTER TABLE {table} VALIDATE CONSTRAINT {name}, or make the constraint again"),
                    )?;
                    below.push((t.oid, c.name.clone()));
                }
            }
        }
        hold.retain(|oid| !fall.contains(oid));
        if hold.is_empty() && held.is_empty() && fall.is_empty() && unsaved.is_empty() {
            return Ok(());
        }
        Self::change_catalog(db, "the constraints that hold", |cat| {
            cat.unsaved.extend(&unsaved);
            for t in cat.tables.values().filter(|t| t.constraints.iter().any(|c| c.validated && fall.contains(&c.oid))).cloned().collect::<Vec<_>>() {
                let mut t = (*t).clone();
                t.constraints.iter_mut().filter(|c| fall.contains(&c.oid)).for_each(|c| c.validated = false);
                cat.put_table(t);
            }
            for (oid, name) in &held {
                if let Some(mut d) = cat.domains.get(oid).map(|d| (**d).clone()) {
                    d.invalid.retain(|n| n != name);
                    cat.domains.insert(*oid, Arc::new(d));
                }
            }
            for t in cat.tables.values().filter(|t| t.constraints.iter().any(|c| hold.contains(&c.oid))).cloned().collect::<Vec<_>>() {
                let mut t = (*t).clone();
                t.constraints.iter_mut().filter(|c| hold.contains(&c.oid)).for_each(|c| c.validated = true);
                cat.put_table(t);
            }
        })
    }

    /// Index key format 5 also changed the order partition keys compare in where that isn't the
    /// values' bytes: an enum's, a bpchar's, an array's, a range's and a composite's. A partitioned table whose bounds and rows are
    /// where the new order puts them follows it from here on; any other stays on the order
    /// before (`Catalog::partition_old_order`), with a warning that names it. The same with one whose key's
    /// collation was a name (`Catalog::recollated`).
    fn check_partition_order(&self, db: &Arc<Database>, from: u32) -> Result<()> {
        use crate::catalog::partition;
        let cat = db.catalog();
        let mut stay = Vec::new();
        let recollated = |oid: &u32| cat.recollated.contains_key(oid) && !cat.partition_old_order.contains(oid);
        let mut look = if from < 5 { Self::reordered_partitions(&cat) } else { Vec::new() };
        if from < 8 {
            look.extend(partition::reordered_by_class(&cat).into_iter().filter(|o| !look.contains(o)).collect::<Vec<_>>());
        }
        let reordered = look.clone();
        // (What fails tells nothing of such a one: `Doubt::Called`.)
        let only_called = |oid: &u32| from >= 5 && cat.recollated.get(oid) == Some(&Doubt::Called);
        look.extend(cat.recollated.keys().filter(|o| recollated(o) && !look.contains(o)).copied().collect::<Vec<_>>());
        for t in look.into_iter().filter_map(|o| cat.table(o)).filter(|t| t.partkey.is_some()) {
            // (One that can't be told is told already, and what more there is to say of it.)
            if t.partkey.iter().flat_map(|k| &k.cols).any(|k| k.expr.as_ref().is_some_and(|d| d.uses.is_broken())) {
                stay.push(t.oid);
                continue;
            }
            let name = |t: &crate::catalog::Table| {
                format!("{}.{}", crate::catalog::quote_ident(cat.schema_name(t.schema)), crate::catalog::quote_ident(&t.name))
            };
            let mut misplaced = 0;
            // (In a statement of the database's: what compares under its default collation asks the
            // thread's statement for it.)
            let mut s = self.upgrade_session(db)?;
            s.apply_begin();
            let agree = s.apply_step(|ctx| {
                crate::session::maintain::as_owner(ctx, t.owner, |_| Ok(partition::bounds_agree(&cat, t, partition::key_collations(&cat, t))))
            });
            let agree = match agree {
                Ok(agree) => agree,
                Err(e) if self.passing(&e) => return Err(e),
                // (Its key's comparison function fails: no statement reads the table before that is
                // mended. The database opens.)
                Err(e) if only_called(&t.oid) => {
                    Self::tell(db, Class::Known, format!("table {}", name(t)), format!("its partitions' bounds could not be compared, and it goes on as before: {}", Self::without_values(&e)), "", String::new())?;
                    s.apply_commit()?;
                    continue;
                }
                Err(e) => {
                    Self::tell(db, Class::Unenforced, format!("table {}", name(t)), format!("its partitions' bounds could not be compared, and it is left in the order builds before gave its key: {}", Self::without_values(&e)), "every partition is read", LOAD_BY_ROOT.into())?;
                    s.apply_commit()?;
                    stay.push(t.oid);
                    continue;
                }
            };
            if agree {
                for leaf in cat.inheritors(t.oid).into_iter().skip(1).filter_map(|o| cat.table(o)) {
                    if leaf.partkey.is_some() || leaf.foreign.is_some() {
                        continue;
                    }
                    match s.apply_step(|ctx| crate::session::maintain::as_owner(ctx, t.owner, |ctx| crate::exec::dml::misplaced_rows(leaf, t.oid, ctx))) {
                        Ok(n) => misplaced += n,
                        Err(e) if self.passing(&e) => return Err(e),
                        // (A key's expression that fails: nothing says where the row belongs. The
                        // database opens.)
                        Err(e) => {
                            Self::tell(db, Class::Known, format!("partition {}", name(leaf)), format!("whether its rows are where they belong could not be looked at: {}", Self::without_values(&e)), "", String::new())?;
                            misplaced += u64::from(!only_called(&t.oid));
                            break;
                        }
                    }
                }
            }
            s.apply_commit()?;
            if !agree || misplaced > 0 {
                let hashed = t.partkey.as_ref().is_some_and(|k| k.strategy == partition::PartStrategy::Hash);
                let how = match agree {
                    _ if recollated(&t.oid) => "a new table made from its dump follows its key as the collation, the literals and the functions in it are taken now, which isn't how they were put there",
                    _ if hashed => "a new table made from its dump has each where its value belongs (labels of its enum were renamed)",
                    true => "a new table made from its dump follows the type's order",
                    false => "its bounds cross in the type's order, so a new table needs other ones",
                };
                let wrong = match agree {
                    true => format!("partitioned table left in the order builds before gave its key: {misplaced} rows are in another partition than its key says now"),
                    false => "partitioned table left in the order builds before gave its key: its bounds don't agree with the key's order now".to_string(),
                };
                // (Rows go by the key as it is now, but for a type's order of before.)
                let column = t.live_columns().find(|(_, c)| c.generated.is_none() && c.identity.is_none()).map(|(_, c)| crate::catalog::quote_ident(&c.name));
                let mend = match column.filter(|_| agree && !reordered.contains(&t.oid)) {
                    Some(c) => format!("UPDATE {} SET {c} = {c} moves each row to its partition, and its triggers fire for each; a dump is right after it. {how}. Before the UPDATE, dump it with pg_dump --load-via-partition-root", name(t)),
                    None => format!("{how}. {LOAD_BY_ROOT}"),
                };
                Self::tell(db, Class::Unenforced, format!("table {}", name(t)), wrong, "every partition is read", mend)?;
                stay.push(t.oid);
            }
        }
        if !stay.is_empty() {
            Self::change_catalog(db, "the partition order", |c| c.partition_old_order.extend(stay.iter().copied()))?;
        }
        if from >= 5 {
            return Ok(());
        }
        // An empty table needn't follow rows of the hash before (`PartKey::hash`): it is as a new one. (What a
        // prepared transaction put there isn't seen here.)
        if db.twophase().in_database(db.oid) > 0 {
            return Ok(());
        }
        let cat = db.catalog();
        let mut s = self.upgrade_session(db)?;
        s.apply_begin();
        let empty = s.apply_step(|ctx| {
            let mut out = Vec::new();
            for t in cat.tables.values().filter(|t| partition::with_key_hash(&cat, t).is_some()) {
                let leaves = cat.inheritors(t.oid).into_iter().filter_map(|o| cat.table(o)).filter(|l| l.partkey.is_none());
                if crate::exec::dml::hold_no_row(leaves, ctx)? {
                    out.push(t.oid);
                }
            }
            Ok(out)
        })?;
        s.apply_commit()?;
        if empty.is_empty() {
            return Ok(());
        }
        Self::change_catalog(db, "the hash of empty partitioned tables", |c| {
            for oid in &empty {
                if let Some(t) = c.table(*oid).and_then(|t| partition::with_key_hash(c, t)) {
                    c.put_table(t);
                }
            }
        })
    }

    /// Commit `f`'s change of `db`'s catalog.
    fn change_catalog(db: &Arc<Database>, what: &str, f: impl Fn(&mut Catalog)) -> Result<()> {
        for _ in 0..20 {
            let from = db.catalog();
            let mut c: Catalog = (*from).clone();
            f(&mut c);
            let mut txn = db.begin(Isolation::ReadCommitted, false, Arc::new(AtomicBool::new(false)));
            txn.set_catalog_from(c, &from)?;
            match txn.commit() {
                Ok(_) => return Ok(()),
                Err(e) if e.code == code::SERIALIZATION_FAILURE => continue,
                Err(e) => return Err(e),
            }
        }
        Err(internal(format!("could not record {what} of database \"{}\"", db.name)))
    }

    /// Whether index `oid` keeps rows out: a unique one, or an exclusion constraint's.
    fn enforces(c: &Catalog, oid: u32) -> bool {
        use crate::catalog::ConstraintKind;
        let Some(ix) = c.index(oid) else { return false };
        ix.unique
            || c.index_table(ix.table).is_some_and(|t| {
                t.constraints.iter().any(|k| k.kind.index() == Some(oid) && matches!(k.kind, ConstraintKind::Exclusion { .. }))
            })
    }

    /// Index `oid` marked in `c` as one the upgrade has to build again.
    fn to_rebuild(c: &mut Catalog, oid: u32) {
        // (Not one a failed concurrent build left. One that enforces something refuses the rows
        // that need it until it is built again; the others' marks go when they are dealt with.)
        if let Some(ix) = c.index(oid).filter(|ix| ix.valid || (!ix.not_ready && ix.unique)) {
            let was = if ix.valid { NOT_REBUILT } else { "its rebuild has not run" };
            c.unbuilt_indexes.entry(oid).or_insert_with(|| was.into());
        }
        Self::unread(c, oid);
    }

    /// Index `oid` made INVALID in `c` (a REINDEX of it builds it again) and not ready: writers
    /// don't keep up its entries, which have the keys before the format (they keep up a ready
    /// one, INVALID or not, `bound_indexes`).
    fn unread(c: &mut Catalog, oid: u32) {
        if let Some(ix) = c.index(oid).map(|ix| (**ix).clone()) {
            c.put_index(crate::catalog::Index { valid: false, not_ready: true, ..ix });
        }
    }

    /// The format `dbname`'s catalog is stored in (what an older build looks at).
    #[doc(hidden)]
    pub fn catalog_format_for_test(&self, dbname: &str) -> Result<u32> {
        let entry = self.entry(dbname).ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        let head = db.store.get(crate::txn::CATALOG_KEY, db.store.visible_ts())?.ok_or_else(|| internal("no catalog"))?;
        let head: serde_json::Value = serde_json::from_slice(&head).map_err(|e| internal(e.to_string()))?;
        Ok(head["catalog_format"].as_u64().unwrap_or(0) as u32)
    }

    /// Run `sql` in `dbname` as the build before would: with no upgrade.
    #[doc(hidden)]
    pub fn without_index_upgrade_for_test(&self, dbname: &str, sql: &str) -> Result<()> {
        let entry = self.entry(dbname).ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        self.internal_session(&db).query(sql).map(drop)
    }

    /// Roll back `dbname`'s prepared transactions without a login in it, as the build before
    /// would have.
    #[doc(hidden)]
    pub fn drop_prepared_for_test(&self, dbname: &str) -> Result<()> {
        let entry = self.entry(dbname).ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        let mut s = self.internal_session(&db);
        for gid in db.twophase().gids(db.oid, false) {
            s.query(&format!("ROLLBACK PREPARED '{gid}'"))?;
        }
        Ok(())
    }

    /// The indexes of `dbname` an upgrade from index key format `from` rebuilds.
    #[doc(hidden)]
    pub fn reencoded_indexes_for_test(&self, dbname: &str, from: u32) -> Result<Vec<String>> {
        let entry = self.entry(dbname).ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        let names = Self::reencoded_indexes(&db.catalog(), from);
        Ok(names.into_iter().map(|n| n.0).collect())
    }

    /// Testing the upgrade: what the build before does with prepared transaction `gid` of a database this one hasn't
    /// upgraded.
    #[doc(hidden)]
    pub fn rollback_prepared_for_test(&self, dbname: &str, gid: &str) -> Result<()> {
        let entry = self.entry(dbname).ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        self.internal_session(&db).query(&format!("ROLLBACK PREPARED '{gid}'")).map(drop)
    }

    /// Testing the upgrade: rebuild `dbname`'s affected indexes in the legacy key format and
    /// record that format.
    #[doc(hidden)]
    pub fn downgrade_index_keys_for_test(&self, dbname: &str) -> Result<()> {
        let entry = self
            .entry(dbname)
            .ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        let names = Self::reencoded_indexes(&db.catalog(), 0);
        Self::change_catalog(&db, "the formats before", |c| {
            names.iter().for_each(|n| Self::unread(c, n.1));
            c.partition_old_order.clear();
            c.catalog_format = crate::catalog::persist::RECORDS_FORMAT;
        })?;
        let mut s = self.internal_session(&db);
        crate::storage::keys::with_legacy_index_keys(|| -> Result<()> {
            for (n, _) in &names {
                s.query(&format!("REINDEX INDEX {n}"))?;
            }
            Ok(())
        })?;
        Self::set_index_key_format(&db, 0)
    }

    /// Testing: `dbname` as one whose index entries are in `format`, and its catalog of a build before.
    #[doc(hidden)]
    pub fn set_index_key_format_for_test(&self, dbname: &str, format: u32) -> Result<()> {
        let entry = self.entry(dbname).ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        if let Some(before) = [(5, 6), (6, 8), (7, 9)].into_iter().find(|f| f.0 == format).map(|f| f.1) {
            Self::change_catalog(&db, "the catalog format before", |c| c.catalog_format = before)?;
        }
        Self::set_index_key_format(&db, format)
    }

    /// Testing: an upgrade of `dbname` to index key format `to` (0: of a build that didn't say) that ended with `index` still to do.
    #[doc(hidden)]
    pub fn begin_index_upgrade_for_test(&self, dbname: &str, to: u32, index: &str) -> Result<()> {
        let entry = self.entry(dbname).ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        let oid = db.catalog().indexes.values().find(|ix| ix.name == index).map(|ix| ix.oid).ok_or_else(|| internal("no such index"))?;
        Self::change_catalog(&db, "the start of an index key upgrade", |c| {
            (c.index_keys_begun, c.index_keys_for) = (true, to);
            Self::to_rebuild(c, oid);
        })
    }

    /// Testing: index `index` as the upgrade to format 4 left one over rows its new keys found equal:
    /// INVALID, kept up on the bpchar keys before (`Catalog::bpchar_legacy_keys`), the database in format 4.
    #[doc(hidden)]
    pub fn leave_on_bpchar_keys_for_test(&self, dbname: &str, index: &str) -> Result<()> {
        let entry = self.entry(dbname).ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        let oid = db.catalog().indexes.values().find(|ix| ix.name == index).map(|ix| ix.oid).ok_or_else(|| internal("no such index"))?;
        Self::change_catalog(&db, "the bpchar keys", |c| {
            c.bpchar_legacy_keys.insert(oid);
            if let Some(ix) = c.index(oid).map(|ix| (**ix).clone()) {
                c.put_index(crate::catalog::Index { valid: false, not_ready: false, ..ix });
            }
        })?;
        Self::set_index_key_format(&db, 4)
    }

    /// Record `db`'s table storage format.
    fn set_storage_format(db: &Arc<Database>, format: u32) -> Result<()> {
        for _ in 0..20 {
            let from = db.catalog();
            let mut c: Catalog = (*from).clone();
            c.storage_format = format;
            let mut txn = db.begin(Isolation::ReadCommitted, false, Arc::new(AtomicBool::new(false)));
            txn.set_catalog_from(c, &from)?;
            match txn.commit() {
                Ok(_) => return Ok(()),
                Err(e) if e.code == code::SERIALIZATION_FAILURE => continue,
                Err(e) => return Err(e),
            }
        }
        Err(internal(format!(
            "could not record the storage format of database \"{}\"",
            db.name
        )))
    }

    /// A database from before the current storage format: the tables whose rows are keyed
    /// by their primary key's values (deferrable ones' too, which could lose rows) are
    /// re-keyed by hidden row ids in heap order, their primary key made an index of its own
    /// and their other indexes pointed at the new keys; then the format is recorded (once,
    /// before its first session). A table moves in transactions of a bounded size (see
    /// `unkey_table`), so an interrupted upgrade carries on where it stopped.
    fn upgrade_storage(&self, db: &Arc<Database>) -> Result<()> {
        if db.catalog().storage_format >= crate::storage::keys::STORAGE_FORMAT {
            return Ok(());
        }
        let _g = db.upgrading.lock();
        let cat = db.catalog();
        if cat.storage_format >= crate::storage::keys::STORAGE_FORMAT {
            return Ok(());
        }
        // (A `roll_pk_clustered` table is keyed by its primary key on purpose.)
        let keyed: Vec<u32> = cat
            .tables
            .values()
            .filter(|t| t.storage_pkey().is_some() && !t.pk_clustered())
            .map(|t| t.oid)
            .collect();
        drop(cat);
        let mut rows = 0;
        for &oid in &keyed {
            rows += Self::unkey_table(db, oid)?;
        }
        if !keyed.is_empty() {
            info!(database = %db.name, tables = keyed.len(), rows, "re-keyed primary-keyed tables for the current storage format");
        }
        Self::set_storage_format(db, crate::storage::keys::STORAGE_FORMAT)
    }

    /// Whether `db`'s definitions are still an older build's: nothing but a login reads them.
    fn needs_names(db: &Database) -> bool {
        db.catalog().names_format < crate::catalog::old_defs::NAMES_FORMAT
    }

    /// A database from before the current names format: its definitions are given what their names mean
    /// (`catalog::old_defs`), once, before its first session. All in one commit: a crash leaves them all
    /// as they were.
    fn upgrade_names(&self, db: &Arc<Database>) -> Result<()> {
        if !Self::needs_names(db) {
            return Ok(());
        }
        let _g = db.upgrading.lock();
        if !Self::needs_names(db) {
            return Ok(());
        }
        self.refuse_prepared(db)?;
        for _ in 0..20 {
            let mut s = self.internal_session(db);
            s.state.upkeep.set(true);
            let (from, mut cat) = s.own_step(|ctx| {
                let from = ctx.catalog();
                crate::catalog::old_defs::upgrade(ctx, &from).map(|r| (from, r))
            })?;
            drop(s);
            // (Nobody reads one in the order of a collation before, however this ends: `upgrade_index_keys`
            // builds it again.)
            let again: Vec<u32> = Self::reencoded_indexes(&cat, u32::MAX).into_iter().map(|x| x.1).collect();
            again.into_iter().for_each(|oid| Self::to_rebuild(&mut cat, oid));
            let mut txn = db.begin(Isolation::ReadCommitted, false, Arc::new(AtomicBool::new(false)));
            txn.set_catalog_from(cat, &from)?;
            match txn.commit() {
                Ok(_) => return Ok(()),
                Err(e) if e.code == code::SERIALIZATION_FAILURE => continue,
                Err(e) => return Err(e),
            }
        }
        Err(internal(format!("could not record the names format of database \"{}\"", db.name)))
    }

    /// Rows that builds before 9a6faba8 stored with a TID another row of their table holds
    /// (or with none) get one of their own (`sizing::duplicate_tids`), so ctids stay unique
    /// and the table's heap model is laid out at its rows' stored TIDs. Once per database,
    /// before its first session; a database checked (or new) has a key saying so and reads
    /// nothing again.
    fn repair_tids(&self, db: &Arc<Database>) -> Result<()> {
        use crate::exec::sizing;
        if sizing::tids_checked(db)? {
            return Ok(());
        }
        let _g = db.upgrading.lock();
        if sizing::tids_checked(db)? {
            return Ok(());
        }
        let tables: Vec<u32> = db.catalog().tables.values().filter(|t| !t.temporary).map(|t| t.oid).collect();
        let mut moved = 0;
        for oid in tables {
            let fix = sizing::duplicate_tids(db, oid)?;
            for batch in fix.chunks(10_000) {
                Self::upgrade_batch(db, &mut |txn| {
                    for (k, tid) in batch {
                        if let Some(b) = txn.get(k)? {
                            txn.put(k.clone(), crate::exec::scan::with_tid(&b, *tid)?)?;
                        }
                    }
                    Ok(())
                })?;
            }
            if !fix.is_empty() {
                moved += fix.len();
                sizing::dropped(&[oid], db);
            }
        }
        if moved > 0 {
            info!(database = %db.name, rows = moved, "gave rows stored with another row's TID one of their own");
        }
        sizing::set_tids_checked(db)
    }

    /// Foreign keys that older builds left broken are mended (`ddl::ri_oids`). Once per
    /// database, before its first session. It waits for prepared transactions, which can have changed the same tables: the
    /// next login after them does it. Beside other sessions it is done again by the next login (one can have an oid that
    /// nobody sees yet). What fails keeps nobody out.
    fn part_trigger_oids(&self, db: &Arc<Database>) -> Result<()> {
        use crate::session::ddl::ri_oids;
        if ri_oids::checked(db)? || db.twophase().in_database(db.oid) > 0 {
            return Ok(());
        }
        let _g = db.upgrading.lock();
        if ri_oids::checked(db)? {
            return Ok(());
        }
        let alone = db.sessions.load(Ordering::Acquire) == 0;
        let look = || ri_oids::mend(&mut (*db.catalog()).clone());
        let found = look();
        let done = match found.count() {
            0 => Ok(()),
            _ => Self::change_catalog(db, "what its foreign keys are made of", |c| {
                ri_oids::mend(c);
            }),
        };
        let done = done.and_then(|_| match found.count() {
            0 => Ok(()),
            _ if look().count() == 0 => Ok(()),
            _ => Err(internal("some still are")),
        });
        let done = done.and_then(|_| if alone { ri_oids::set_checked(db) } else { Ok(()) });
        if let Err(e) = done {
            warn!(database = %db.name, error = %e.message, "foreign keys that an older version left broken were not mended: the next login tries again");
        } else if found.count() > 0 {
            info!(database = %db.name, oids = found.parted, parts = found.gathered, "mended foreign keys that an older version left without oids of their own for their triggers, or without what they have for the partitions they refer to");
            for key in &found.unsure {
                warn!(database = %db.name, %key, "an older version's DETACH PARTITION had cut this foreign key off from what keeps the rows it refers to: some may be gone. It is NOT VALID until ALTER TABLE ... VALIDATE CONSTRAINT has checked its rows");
            }
        }
        Ok(())
    }

    /// Run one batch of the storage upgrade in a transaction of its own (`f` writes it),
    /// again on a serialization failure; then count it (for tests).
    fn upgrade_batch(db: &Arc<Database>, f: &mut dyn FnMut(&mut Txn) -> Result<()>) -> Result<()> {
        for _ in 0..20 {
            let mut txn = db.begin(Isolation::ReadCommitted, false, Arc::new(AtomicBool::new(false)));
            f(&mut txn)?;
            match txn.commit() {
                Ok(_) => {
                    let n = UPGRADE_BATCHES.fetch_add(1, Ordering::Relaxed) + 1;
                    if UPGRADE_STOP_AFTER.load(Ordering::Relaxed) == n {
                        return Err(internal("storage upgrade stopped for a test"));
                    }
                    return Ok(());
                }
                Err(e) if e.code == code::SERIALIZATION_FAILURE => continue,
                Err(e) => return Err(e),
            }
        }
        Err(internal(format!(
            "could not move a batch of rows in database \"{}\"",
            db.name
        )))
    }

    /// The next batch of entries in `[start, end)` from `from` on: about `UPGRADE_BATCH_BYTES`
    /// of keys and values (at least one entry), and where the one after starts.
    fn upgrade_slice(
        txn: &Txn,
        from: &[u8],
        end: &[u8],
    ) -> Result<(Vec<(Vec<u8>, bytes::Bytes)>, Vec<u8>)> {
        let limit = UPGRADE_BATCH_BYTES.load(Ordering::Relaxed);
        let mut out = Vec::new();
        let mut bytes = 0;
        for e in txn.scan(from, end) {
            let (k, v) = e?;
            bytes += k.len() + v.len();
            out.push((k, v));
            if bytes >= limit {
                break;
            }
        }
        let next = match out.last() {
            Some((k, _)) => {
                let mut n = k.clone();
                n.push(0);
                n
            }
            None => end.to_vec(),
        };
        Ok((out, next))
    }

    /// Move one table's rows from its primary key's values to hidden row ids (see
    /// `upgrade_storage`); the number of rows moved. Each step goes in batches of about
    /// `UPGRADE_BATCH_BYTES`, each a transaction of its own that leaves the table's key space
    /// in a state the next run of the upgrade resumes from (the catalog changes last, so
    /// until then the table reads as it did):
    ///
    /// 1. Rows go from their keys to a staging space keyed in heap order (the rows' recorded
    ///    heap TIDs, then the rest in key order, as a heap laid out afresh puts them). The
    ///    batch that empties the table also records that the rows are staged.
    /// 2. In that order, each staged row gets the next row id: its new key, its primary key
    ///    entry, and a map from its old key to the new one.
    /// 3. Each other index's entries move, pointed at the new keys, under an index id of its
    ///    own (old and new keys can coincide: a separate space keeps them apart).
    /// 4. The map goes; then the catalog takes the new layout and the indexes' new ids.
    fn unkey_table(db: &Arc<Database>, oid: u32) -> Result<usize> {
        use crate::catalog::IndexKey;
        use crate::storage::keys::{index_prefix, prefix_end};
        let cat = db.catalog();
        let Some(t) = cat
            .tables
            .get(&oid)
            .filter(|t| t.storage_pkey().is_some() && !t.pk_clustered())
            .cloned()
        else {
            return Ok(0);
        };
        let mut nt = (*t).clone();
        let Some(pk) = t.pkey_index.and_then(|i| cat.indexes.get(&i)).cloned() else {
            return Err(internal(format!(
                "primary key index of table \"{}\" not found",
                t.name
            )));
        };
        // (The same ids on every run: the catalog is unchanged until the end.)
        let mut pix = (*pk).clone();
        // (Keyed under its columns' collations, as the current index key format has them.)
        let pcolls = crate::sql::binder::column_key_colls(&cat, &t, &pk);
        pix.id = nt.next_index_id;
        nt.next_index_id += 1;
        nt.pkey_unkeyed = true;
        let mut others = Vec::new();
        for ioid in &t.indexes {
            if let Some(ix) = cat.indexes.get(ioid).filter(|ix| ix.id != 0) {
                let mut moved = (**ix).clone();
                moved.id = nt.next_index_id;
                nt.next_index_id += 1;
                others.push((ix.id, moved));
            }
        }
        drop(cat);
        let data = index_prefix(oid, 0);
        let data_end = prefix_end(&data);
        let stage = index_prefix(oid, UPGRADE_STAGE_ROWS);
        let stage_end = prefix_end(&stage);
        let map = index_prefix(oid, UPGRADE_STAGE_MAP);
        let map_end = prefix_end(&map);
        let staged = index_prefix(oid, UPGRADE_STAGED);
        let mut rows = 0;

        // 1. Stage the rows in heap order.
        let done = {
            let txn = db.begin(Isolation::ReadCommitted, false, Arc::new(AtomicBool::new(false)));
            txn.get(&staged)?.is_some()
        };
        if !done {
            let mut from = data.clone();
            loop {
                // (Set by the batch that commits: a retried one starts over.)
                let (mut last, mut after) = (false, Vec::new());
                Self::upgrade_batch(db, &mut |txn| {
                    let (batch, next) = Self::upgrade_slice(txn, &from, &data_end)?;
                    for (key, bytes) in &batch {
                        let mut sk = stage.clone();
                        match crate::exec::scan::stored_tid(bytes) {
                            Some((block, off)) => {
                                sk.push(0);
                                sk.extend_from_slice(&block.to_be_bytes());
                                sk.extend_from_slice(&off.to_be_bytes());
                            }
                            None => sk.push(1),
                        }
                        sk.extend_from_slice(&key[data.len()..]);
                        txn.delete(key.clone())?;
                        txn.put(sk, bytes.to_vec())?;
                    }
                    last = batch.is_empty();
                    if last {
                        txn.put(staged.clone(), Vec::new())?;
                    }
                    after = next;
                    Ok(())
                })?;
                if last {
                    break;
                }
                from = after;
            }
        }

        // 2. Row ids in heap order, the primary key's entries, the map of old keys.
        let seq = crate::session::ddl::rowid_sequence(&nt);
        let mut from = stage.clone();
        loop {
            let (mut moved, mut after) = (0, Vec::new());
            Self::upgrade_batch(db, &mut |txn| {
                let (batch, next) = Self::upgrade_slice(txn, &from, &stage_end)?;
                let (last, called) = db.seq_state(&seq)?;
                let mut id = if called { last + 1 } else { last };
                for (sk, bytes) in &batch {
                    let suffix = match sk.get(stage.len()) {
                        Some(0) => &sk[stage.len() + 7..],
                        _ => &sk[stage.len() + 1..],
                    };
                    let row = crate::exec::scan::decode_table_row(&nt, bytes)?;
                    let nkey = crate::exec::scan::data_key(&nt, &row, Some(id));
                    id += 1;
                    let mut vals = Vec::with_capacity(pix.columns.len());
                    for c in &pix.columns {
                        match c.key {
                            IndexKey::Column(i) => {
                                vals.push(row.get(i).cloned().unwrap_or(crate::types::Value::Null))
                            }
                            IndexKey::Expr(_) => {
                                return Err(internal(format!(
                                    "primary key of table \"{}\" has an expression",
                                    t.name
                                )));
                            }
                        }
                    }
                    txn.delete(sk.clone())?;
                    txn.put(
                        crate::exec::scan::index_entry_key(&nt, &pix, &vals, &nkey, &pcolls),
                        nkey.clone(),
                    )?;
                    let mut mk = map.clone();
                    mk.extend_from_slice(suffix);
                    txn.put(mk, nkey.clone())?;
                    txn.put(nkey, bytes.to_vec())?;
                }
                if id > 1 && !batch.is_empty() {
                    db.setval(&seq, id - 1, true)?;
                }
                (moved, after) = (batch.len(), next);
                Ok(())
            })?;
            if moved == 0 {
                break;
            }
            rows += moved;
            from = after;
        }

        // 3. The other indexes' entries (ending with the data key's suffix and holding the
        // key), pointed at the new keys under their new ids.
        for (old_id, moved) in &others {
            let start = index_prefix(oid, *old_id);
            let end = prefix_end(&start);
            let to = index_prefix(oid, moved.id);
            let mut from = start.clone();
            loop {
                let (mut empty, mut after) = (false, Vec::new());
                Self::upgrade_batch(db, &mut |txn| {
                    let (batch, next) = Self::upgrade_slice(txn, &from, &end)?;
                    empty = batch.is_empty();
                    for (ek, ev) in &batch {
                        let mut nek = to.clone();
                        let mut mk = map.clone();
                        mk.extend_from_slice(ev.get(data.len()..).unwrap_or_default());
                        match txn.get(&mk)? {
                            Some(nkey) if ev.len() >= data.len() => {
                                let cut = ek.len().saturating_sub(ev.len() - data.len());
                                nek.extend_from_slice(&ek[start.len()..cut.max(start.len())]);
                                nek.extend_from_slice(&nkey[data.len()..]);
                                txn.put(nek, nkey.to_vec())?;
                            }
                            // (An entry of no row: kept as it was.)
                            _ => {
                                nek.extend_from_slice(&ek[start.len()..]);
                                txn.put(nek, ev.to_vec())?;
                            }
                        }
                        txn.delete(ek.clone())?;
                    }
                    after = next;
                    Ok(())
                })?;
                if empty {
                    break;
                }
                from = after;
            }
        }

        // 4. The map goes; the catalog takes the new layout.
        let mut from = map.clone();
        loop {
            let (mut empty, mut after) = (false, Vec::new());
            Self::upgrade_batch(db, &mut |txn| {
                let (batch, next) = Self::upgrade_slice(txn, &from, &map_end)?;
                empty = batch.is_empty();
                for (k, _) in batch {
                    txn.delete(k)?;
                }
                after = next;
                Ok(())
            })?;
            if empty {
                break;
            }
            from = after;
        }
        Self::upgrade_batch(db, &mut |txn| {
            txn.delete(staged.clone())?;
            let from = db.catalog();
            let mut c: Catalog = (*from).clone();
            c.indexes.insert(pix.oid, Arc::new(pix.clone()));
            for (_, moved) in &others {
                c.indexes.insert(moved.oid, Arc::new(moved.clone()));
            }
            c.tables.insert(oid, Arc::new(nt.clone()));
            txn.set_catalog_from(c, &from)
        })?;
        // Its models were of the old keys: laid out again when next needed.
        let mut forget: Vec<u32> = vec![oid];
        forget.extend(t.indexes.iter().chain(&t.pkey_index));
        crate::exec::sizing::dropped(&forget, db);
        Ok(rows)
    }

    /// Testing the upgrade: move tables in batches of about this many bytes of row data
    /// (the default is tens of megabytes).
    #[doc(hidden)]
    pub fn set_upgrade_batch_bytes_for_test(bytes: usize) {
        UPGRADE_BATCH_BYTES.store(bytes.max(1), Ordering::Relaxed);
    }

    /// Testing the upgrade: the number of batch transactions committed so far, and stop
    /// (fail) the upgrade right after the `n`th (0: never).
    #[doc(hidden)]
    pub fn upgrade_batches_for_test(stop_after: usize) -> usize {
        UPGRADE_STOP_AFTER.store(stop_after, Ordering::Relaxed);
        UPGRADE_BATCHES.load(Ordering::Relaxed)
    }

    /// Testing the upgrade: record `dbname` as in the legacy storage format (its tables
    /// made with `storage::keys::with_legacy_pk_storage` are stored that way).
    #[doc(hidden)]
    pub fn downgrade_storage_for_test(&self, dbname: &str) -> Result<()> {
        let entry = self
            .entry(dbname)
            .ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        Self::set_storage_format(&db, 0)
    }

    /// Downgrading to a build of catalog format 1 (round 19 and before; `roll-engine
    /// --downgrade-catalog`): every database's catalog stored as such a build reads it
    /// (comments in the header again). Run it on a data directory the server last stopped
    /// cleanly, before any other session; the older build then opens it. (Opening it with
    /// this build again upgrades it again.) The databases' names. Refused where one's index
    /// entries are in format 5 already: there is no way back from that.
    pub fn downgrade_catalogs(&self) -> Result<Vec<String>> {
        let entries: Vec<DbEntry> = self.registry.lock().databases.clone();
        // (Its index entries are in an order such a build doesn't know: it would find nothing by them
        // and take duplicates. Asked of all before one is written.)
        let mut ahead = Vec::new();
        for entry in &entries {
            // (Catalog format 6: an upgrade begun, some of its indexes rebuilt, whether it ended or not; 7:
            // definitions that say what their names mean.)
            let cat = self.open_db(entry)?.catalog();
            if cat.index_key_format >= 5 || cat.catalog_format >= 6 {
                ahead.push(format!("\"{}\"", entry.name));
            }
        }
        if !ahead.is_empty() {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                format!("no older build can read database {}: dump it with this build (pg_dumpall) and restore it into a data directory of the older one", ahead.join(", ")),
            )
            .detail("Its definitions and index entries are stored as this build stores them from a database's first login on, and in every new one. Nothing was changed."));
        }
        let mut out = Vec::new();
        for entry in entries {
            let db = self.open_db(&entry)?;
            let writes = crate::catalog::persist::downgrade_writes(&db.catalog())?;
            db.store.commit(writes, |_| Ok(()))?;
            out.push(entry.name.clone());
        }
        Ok(out)
    }

    /// What each database's store holds of tables and indexes its catalog doesn't have (`roll-engine
    /// --find-lost-tables`): a line each. A DROP deletes its records with the catalog's entry, so
    /// these are of a table another commit wrote over: until a364-57, one committed in a database
    /// while a role change came into it. Nothing is changed.
    pub fn lost_tables(&self) -> Result<Vec<String>> {
        let entries: Vec<DbEntry> = self.registry.lock().databases.clone();
        let mut out = Vec::new();
        for entry in entries {
            let db = self.open_db(&entry)?;
            let (cat, ts) = (db.catalog(), db.store.visible_ts());
            // (Table 0 is the engine's own records; index 0 a table's rows, the last their large
            // values.)
            let mut from = crate::storage::keys::index_prefix(1, 0);
            while let Some(first) = db.store.scan_raw(&from, &[], ts).next().transpose()? {
                let word = |at: usize| first.0.get(at..at + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
                let (table, index) = (word(0), word(4));
                let prefix = crate::storage::keys::index_prefix(table, index);
                let end = crate::storage::keys::prefix_end(&prefix);
                let known = cat.index_table(table).is_some_and(|t| matches!(index, 0 | crate::storage::toast::SPACE) || t.indexes.iter().chain(&t.pkey_index).any(|i| cat.indexes.get(i).is_some_and(|x| x.id == index)));
                if !known {
                    let (mut n, mut bytes) = (0u64, 0u64);
                    for r in db.store.scan_raw(&prefix, &end, ts) {
                        let (k, v) = r?;
                        n += 1;
                        bytes += (k.len() + v.len()) as u64;
                    }
                    let what = match (cat.index_table(table), index) {
                        (None, crate::storage::toast::SPACE) => format!("large values of the table with oid {table}: the catalog has no such table"),
                        (Some(t), _) => format!("index {index} of table {} (oid {table}): the catalog has no such index", t.name),
                        (None, 0) => format!("table with oid {table}: the catalog has no such table"),
                        (None, _) => format!("index {index} of the table with oid {table}: the catalog has neither"),
                    };
                    out.push(format!("{}: {n} records, {bytes} bytes of {what}", entry.name));
                }
                from = end;
            }
        }
        Ok(out)
    }

    /// Testing the catalog format upgrade: store `dbname`'s catalog as one value, as before
    /// catalog format 1 (`catalog::persist`), and the number of records that took.
    #[doc(hidden)]
    pub fn downgrade_catalog_format_for_test(&self, dbname: &str) -> Result<usize> {
        let entry = self
            .entry(dbname)
            .ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        let (from, to) = crate::catalog::persist::record_range();
        let ts = db.store.visible_ts();
        let records: Vec<Vec<u8>> = db
            .store
            .scan(from, to, ts)
            .map(|r| r.map(|(k, _)| k))
            .collect::<Result<_>>()?;
        let n = records.len();
        let writes = crate::catalog::persist::legacy_writes(&db.catalog(), records)?;
        db.store.commit(writes, |_| Ok(()))?;
        Ok(n)
    }

    /// Testing the catalog format: `dbname`'s stored catalog records (keys and values).
    #[doc(hidden)]
    pub fn catalog_record_bytes_for_test(&self, dbname: &str) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let entry = self
            .entry(dbname)
            .ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        let (from, to) = crate::catalog::persist::record_range();
        let ts = db.store.visible_ts();
        db.store.scan(from, to, ts).map(|r| r.map(|(k, v)| (k, v.to_vec()))).collect()
    }

    /// Testing the catalog format upgrade: the number of catalog records `dbname` has
    /// stored.
    #[doc(hidden)]
    pub fn catalog_records_for_test(&self, dbname: &str) -> Result<usize> {
        let entry = self
            .entry(dbname)
            .ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        let (from, to) = crate::catalog::persist::record_range();
        let ts = db.store.visible_ts();
        Ok(db.store.scan(from, to, ts).count())
    }

    /// Testing the upgrade: `dbname`'s recorded storage format, and the number of its
    /// tables still stored by their primary key (`roll_pk_clustered` ones aside).
    #[doc(hidden)]
    pub fn storage_format_for_test(&self, dbname: &str) -> Result<(u32, usize)> {
        let entry = self
            .entry(dbname)
            .ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        let cat = db.catalog();
        let keyed = cat
            .tables
            .values()
            .filter(|t| t.storage_pkey().is_some() && !t.pk_clustered())
            .count();
        Ok((cat.storage_format, keyed))
    }

    /// Testing the TID repair (`repair_tids`): store the last `n` rows of `table` (in storage
    /// order) with the TIDs of its first `n`, as builds before 9a6faba8 could, and forget
    /// that the database was checked (`n` 0: only count the rows stored with a TID another
    /// holds). Returns that count, before the change.
    #[doc(hidden)]
    pub fn duplicate_tids_for_test(&self, dbname: &str, table: &str, n: usize) -> Result<usize> {
        use crate::exec::{scan, sizing};
        let entry = self
            .entry(dbname)
            .ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        let oid = (db.catalog().tables.values().find(|t| t.name == table).map(|t| t.oid))
            .ok_or_else(|| internal(format!("no table {table}")))?;
        let bad = sizing::duplicate_tids(&db, oid)?.len();
        if n == 0 {
            return Ok(bad);
        }
        let start = crate::storage::keys::index_prefix(oid, 0);
        let end = crate::storage::keys::prefix_end(&start);
        let rows: Vec<(Vec<u8>, bytes::Bytes)> = db.store.scan(&start, &end, db.store.visible_ts()).collect::<Result<_>>()?;
        let mut writes = Vec::new();
        for ((k, v), (_, w)) in rows[rows.len() - n..].iter().zip(&rows[..n]) {
            let tid = scan::stored_tid(w).ok_or_else(|| internal("a row without a TID"))?;
            writes.push((k.clone(), Some(bytes::Bytes::from(scan::with_tid(v, tid)?))));
        }
        db.store.commit(writes, |_| Ok(()))?;
        sizing::forget_tids_checked(&db)?;
        sizing::dropped(&[oid], &db);
        Ok(bad)
    }

    /// Testing the upgrade: `dbname`'s recorded index key format.
    #[doc(hidden)]
    pub fn index_key_format_for_test(&self, dbname: &str) -> Result<u32> {
        let entry = self
            .entry(dbname)
            .ok_or_else(|| internal(format!("no database {dbname}")))?;
        let db = self.open_db(&entry)?;
        Ok(db.catalog().index_key_format)
    }

    /// Number of databases currently open (holding memory).
    pub fn open_databases(&self) -> usize {
        self.open.lock().dbs.len()
    }

    /// Whether database `name` is open to others: published, and its store not stopped.
    #[cfg(test)]
    pub(crate) fn open_to_others(&self, name: &str) -> bool {
        self.open.lock().dbs.values().any(|db| db.name == name && !db.store.fenced())
    }

    /// What its open databases' stores have in memory written to files; `merge`: and the merges
    /// that are due done (tests).
    #[doc(hidden)]
    pub fn databases_flushed_for_test(&self, merge: bool) {
        for db in self.opened_databases() {
            db.store.flush_memtables().unwrap();
            if merge {
                db.store.maybe_compact().unwrap();
            }
        }
    }

    /// The rewrites its open databases' stores put in place and gave up (`Store::rewrite_counts`):
    /// this engine's, not the process's (`storage::rewrite::INSTALLED`, `DROPPED`).
    #[doc(hidden)]
    pub fn rewrite_counts_for_test(&self) -> (u64, u64) {
        self.opened_databases().iter().map(|db| db.store.rewrite_counts()).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
    }

    /// Whether an open database's store is flushing or compacting in the background
    /// (`Store::background_running`).
    #[doc(hidden)]
    pub fn background_running_for_test(&self) -> bool {
        self.opened_databases().iter().any(|db| db.store.background_running())
    }

    /// Every open database's store flushed and compacted into L1 (tests that need the files
    /// in a known state: nothing above the last level).
    #[doc(hidden)]
    pub fn compact_for_test(&self) -> crate::error::Result<()> {
        for db in self.opened_databases() {
            db.store.flush_all()?;
            db.store.compact()?;
        }
        Ok(())
    }

    /// pgss_shmem_shutdown, the postmaster's exit callback: pg_stat_statements' file, with
    /// pg_stat_statements.save (sighup) as the server has it now, the command line's or the
    /// configuration files'. At a clean shutdown and at an immediate one (the postmaster
    /// exits normally after its children quit): kept across both, not across a crash.
    pub fn save_statements(&self) {
        let Some(s) = &self.statements else { return };
        let files = self.conf.loaded();
        let v = self
            .command_line_value("pg_stat_statements.save")
            .map(str::to_string)
            .or_else(|| files.values.get("pg_stat_statements.save").map(|f| f.value.clone()));
        if !v.and_then(|v| crate::session::settings::parse_bool(&v)).unwrap_or(true) {
            return;
        }
        if let Err(e) = crate::ext::pg_stat_statements::file::write(&self.opts.data_dir, s, self.opts.sync) {
            warn!(error = %e, "could not write file \"{}\"", crate::ext::pg_stat_statements::file::NAME);
        }
    }

    /// Flush and close everything (server shutdown).
    pub fn shutdown(&self) {
        // (roll's servers and its containers kill what hasn't stopped after 60 s.)
        let (until, tidy) = (Instant::now() + Duration::from_secs(32), Instant::now() + Duration::from_secs(10));
        let first = !self.stopped.swap(true, Ordering::AcqRel);
        // (Apply workers hold sessions: they end before the databases close.)
        self.workers.shutdown();
        self.autovacuum.shutdown();
        self.repl.drain();
        self.repl.slots.flush();
        for b in self.backends.lock().values() {
            Self::terminate(b);
        }
        let dbs: Vec<(Arc<Database>, Closing<'_>)> = {
            let mut open = self.open.lock();
            // (A database being opened is closed with the others, once it is open.)
            while !open.opening.is_empty() {
                self.reopenable.wait(&mut open);
            }
            let dbs: Vec<(u32, Arc<Database>)> = open.dbs.drain().collect();
            dbs.into_iter()
                .map(|(oid, db)| {
                    open.closing.insert(oid);
                    (db, Closing { engine: self, oid })
                })
                .collect()
        };
        let mut stats = Vec::new();
        for (db, _closing) in dbs {
            stats.push((db.oid, crate::exec::pgstat::for_file(&db)));
            if !db.store.fenced() {
                crate::exec::sizing::persist_estimates(&db);
                if let Err(e) = db.persist_sequences() {
                    warn!(database = %db.name, error = %e, "saving sequence positions failed");
                }
                // A terminated session may still commit. Rebuild as after a crash.
                if db.sessions.load(Ordering::Acquire) == 0 {
                    self.keep_models(&db, Some(until));
                }
            }
            crate::exec::sizing::packed::closed(&db);
            if let Err(e) = db.store.close_tidy(Instant::now() < tidy) {
                warn!(database = %db.name, error = %e, "close failed");
            }
        }
        // Prepared transactions go from memory (their state records stay stored, for the
        // next start); they hold their databases.
        self.twophase.clear();
        // Where the WAL position resumes at the next start.
        let lsn = self.stats.lock().wal_lsn();
        // The cumulative statistics, for the next start (pgstat_write_statsfile), before the
        // registry says the shutdown was clean.
        if first {
            for (oid, s) in &self.open.lock().kept {
                stats.push((*oid, crate::exec::pgstat::Shared {
                    tables: s.tables.clone(),
                    funcs: s.funcs.clone(),
                    db: s.db.clone(),
                    shared_db: s.shared_db.clone(),
                    ..Default::default()
                }));
            }
            let mut saved = crate::exec::pgstat::saved(&self.stats.lock(), self.started, stats);
            saved.subscriptions = crate::sql::func::pubsub::saved_subscription_stats(&self.oids);
            if let Err(e) = crate::exec::pgstat::file::write(&self.opts.data_dir, &saved, lsn, self.opts.sync) {
                warn!(error = %e, "could not write the statistics file");
            }
            self.save_statements();
        }
        let mut r = self.registry.lock();
        r.wal_lsn = lsn;
        r.running = false;
        r.time = crate::types::datetime::Clock::system().now();
        if let Err(e) = self.save(&r) {
            warn!(error = %e, "saving the registry failed");
        }
    }

    /// Close a database that must have no sessions (DROP / RENAME / template copy), and keep
    /// it closed while the result lives (its files are the caller's to copy, move or remove).
    /// `busy` is the error when sessions came in after the caller looked.
    fn close_now(&self, oid: u32, busy: impl FnOnce(usize) -> Error) -> Result<Closing<'_>> {
        let db = {
            let mut open = self.open.lock();
            while open.closing.contains(&oid) || open.opening.contains_key(&oid) {
                self.reopenable.wait(&mut open);
            }
            // (Sessions count themselves under this lock, once they found it still open.)
            if let Some(n) = open
                .dbs
                .get(&oid)
                .map(|db| db.sessions.load(Ordering::SeqCst))
                .filter(|n| *n > 0)
            {
                return Err(busy(n));
            }
            let db = open.dbs.remove(&oid);
            open.closing.insert(oid);
            db
        };
        let closing = Closing { engine: self, oid };
        if let Some(db) = db {
            db.store.close()?;
        }
        Ok(closing)
    }

    /// CountOtherDBBackends: the other sessions and prepared transactions on database
    /// `oid`, after waiting up to 5 s (50 x 100 ms) for them to go (a session exiting, or
    /// one DROP DATABASE ... FORCE just terminated). (0, 0) once there are none.
    fn count_other_backends(&self, oid: u32) -> (usize, usize) {
        let mut tries = 0;
        loop {
            // (An autovacuum worker there is told to go: TerminateOtherDBBackends.)
            self.autovacuum.stop_database(oid);
            // (A session leaving may be out of the backends list but still counted on its
            // open database, which `close_now` checks.)
            let open = self.open.lock().dbs.get(&oid).map_or(0, |db| db.sessions.load(Ordering::SeqCst));
            let n = self.sessions_on(oid, None).len().max(open);
            let p = self.twophase.in_database(oid);
            tries += 1;
            if n + p == 0 || tries == 50 {
                return (n, p);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn busy(name: &str, n: usize) -> Error {
        Error::new(
            code::OBJECT_IN_USE,
            format!("database \"{name}\" is being accessed by other users"),
        )
        .detail(Self::others_detail(n))
    }

    fn source_busy(name: &str, n: usize) -> Error {
        Error::new(
            code::OBJECT_IN_USE,
            format!("source database \"{name}\" is being accessed by other users"),
        )
        .detail(Self::others_detail(n))
    }

    /// pg_database_datname_index.
    fn name_free(r: &Registry, name: &str) -> Result<()> {
        if r.databases.iter().any(|d| d.name == name) {
            return Err(Error::new(code::UNIQUE_VIOLATION, "duplicate key value violates unique constraint \"pg_database_datname_index\"")
                .detail(format!("Key (datname)=({name}) already exists.")));
        }
        Ok(())
    }

    fn others_detail(n: usize) -> String {
        if n == 1 {
            "There is 1 other session using the database.".to_string()
        } else {
            format!("There are {n} other sessions using the database.")
        }
    }

    fn prepared_detail(n: usize) -> String {
        if n == 1 {
            "There is 1 prepared transaction using the database.".to_string()
        } else {
            format!("There are {n} prepared transactions using the database.")
        }
    }

    /// The "is being accessed by other users" error with errdetail_busy_db's detail.
    fn busy_with(name: &str, sessions: usize, prepared: usize) -> Error {
        let e = Error::new(
            code::OBJECT_IN_USE,
            format!("database \"{name}\" is being accessed by other users"),
        );
        e.detail(match (sessions, prepared) {
            (0, p) => Self::prepared_detail(p),
            (s, 0) => Self::others_detail(s),
            (s, p) => format!(
                "There are {s} other session(s) and {p} prepared transaction(s) using the database."
            ),
        })
    }

    fn save(&self, r: &Registry) -> Result<()> {
        write_registry(&self.opts.data_dir, r, self.opts.sync)
    }
}

/// Replace the registry; with `sync`, durably (fsynced, renamed, its directory fsynced): it
/// holds the databases and the cluster-wide catalogs, which a change acknowledged to its
/// client must not lose.
fn write_registry(dir: &Path, r: &Registry, sync: bool) -> Result<()> {
    let data = serde_json::to_vec_pretty(r).map_err(|e| internal(e.to_string()))?;
    crate::storage::durable::replace(&dir.join(REGISTRY_FILE), &data, sync)?;
    Ok(())
}

/// Copy a database's directory (CREATE DATABASE from a template); with `sync`, every file and
/// directory of the copy is fsynced before the registry names it.
fn copy_dir(from: &Path, to: &Path, sync: bool) -> std::io::Result<()> {
    use crate::storage::durable;
    durable::create_dir_all_synced(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let target = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &target, sync)?;
        } else {
            let mut f = durable::DFile::create(&target)?;
            std::io::Write::write_all(&mut f, &std::fs::read(e.path())?)?;
            if sync {
                f.sync_all()?;
            }
        }
    }
    if sync { durable::sync_dir(to) } else { Ok(()) }
}

fn dir_size(p: &Path) -> u64 {
    std::fs::read_dir(p)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| match e.file_type() {
                    Ok(t) if t.is_dir() => dir_size(&e.path()),
                    _ => e.metadata().map(|m| m.len()).unwrap_or(0),
                })
                .sum()
        })
        .unwrap_or(0)
}

impl Cluster for Engine {
    fn server_files(&self) -> Option<&crate::server_files::ServerFiles> {
        self.server_files.as_ref()
    }

    fn server_programs(&self) -> Option<&std::path::Path> {
        self.server_programs.as_deref()
    }

    fn outbound(&self) -> Option<&crate::remote::outbound::Outbound> {
        self.outbound.as_ref()
    }

    fn listen_addr(&self) -> Option<std::net::SocketAddr> {
        self.listen.get().copied()
    }

    fn procs(&self) -> &Arc<crate::txn::procs::Procs> {
        &self.procs
    }

    fn proc_of(&self, pid: i32) -> Arc<crate::txn::procs::Proc> {
        // (The engine's own session, `internal_session`: it is no backend, and takes none of the clients' slots.)
        if pid == 0 {
            return crate::txn::procs::Procs::fallback().assign(crate::txn::procs::ProcKind::Backend, pid);
        }
        let registered = self.backends.lock().get(&pid).map(|b| b.proc.clone());
        match registered {
            Some(Some(p)) => p,
            Some(None) => self.assign_proc(pid, crate::txn::procs::ProcKind::Backend),
            None => self.procs.assign(crate::txn::procs::ProcKind::Backend, pid),
        }
    }

    fn launcher_procs(&self) -> (i32, i32) {
        self.procs.launcher_numbers(self.proc_sizes.0, self.proc_sizes.1)
    }

    fn shared_memory(&self) -> Vec<(&'static str, i64)> {
        // The block cache every database reads through (what shared_buffers' blocks are
        // for: its capacity, allocated whether filled or not), the proc array's slots and
        // pg_stat_statements' entries.
        let mut v = vec![("Buffer Blocks", self.cache.capacity_bytes() as i64), ("PROC", self.procs.memory_bytes() as i64)];
        if let Some(s) = &self.statements {
            v.push(("pg_stat_statements", s.memory_bytes() as i64));
        }
        v
    }

    fn bootstrap_superuser(&self) -> String {
        self.opts.superuser.clone()
    }

    fn superuser_name(&self) -> String {
        let r = self.registry.lock();
        let role = r.shared.as_ref().and_then(|s| s.roles.get(&crate::catalog::BOOTSTRAP_SUPERUSER_OID));
        role.map_or_else(|| self.opts.superuser.clone(), |r| r.name.clone())
    }

    fn logical_workers(&self) -> Option<Arc<crate::repl::apply::Workers>> {
        Some(self.workers.clone())
    }

    fn statements(&self) -> Option<&crate::ext::pg_stat_statements::Store> {
        self.statements.as_ref()
    }

    fn database_owner(&self, name: &str) -> Option<u32> {
        let r = self.registry.lock();
        r.databases.iter().find(|d| d.name == name).map(|d| r.unsaid_owner(d))
    }

    fn database_options(&self, oid: u32) -> DbOptions {
        self.registry
            .lock()
            .databases
            .iter()
            .find(|d| d.oid == oid)
            .map_or_else(DbOptions::default, DbEntry::options)
    }

    fn database_min_mxid(&self, oid: u32) -> Option<crate::txn::multixact::MinMxid> {
        self.registry.lock().databases.iter().find(|d| d.oid == oid).and_then(|d| d.min_mxid)
    }

    fn set_database_min_mxid(&self, oid: u32, m: crate::txn::multixact::MinMxid) -> Result<()> {
        let mut r = self.registry.lock();
        let Some(d) = r.databases.iter_mut().find(|d| d.oid == oid) else {
            return Ok(());
        };
        // (Another VACUUM of the database may have come further since the caller looked.)
        if d.min_mxid.is_some_and(|now| crate::txn::multixact::precedes(m.multi, now.multi)) {
            return Ok(());
        }
        d.min_mxid = Some(m);
        self.save(&r)
    }

    fn others_min_mxid_bound(&self, oid: u32) -> Option<u64> {
        let r = self.registry.lock();
        r.databases.iter().filter(|d| d.oid != oid).map(|d| d.min_mxid.map_or(0, |m| m.bound)).min()
    }

    fn databases(&self) -> Vec<(u32, String, u32)> {
        let r = self.registry.lock();
        r.databases.iter().map(|d| (d.oid, d.name.clone(), r.unsaid_owner(d))).collect()
    }

    fn activity(&self) -> Vec<Activity> {
        let backends = self.backends.lock();
        let mut v: Vec<Activity> = backends
            .values()
            .filter(|b| b.database != 0)
            .map(|b| {
                let mut a = b.activity.lock().clone();
                a.backend_subxacts = b.proc.as_ref().map_or((0, false), |p| p.subxacts());
                // A parallel worker does the leader's work (the engine runs it on the
                // leader's thread): what it waits for is what the leader's work does, and a
                // leader that doesn't take part waits for its workers.
                if let Some(l) = a.leader_pid.and_then(|l| backends.get(&l)) {
                    let l = l.activity.lock();
                    a.wait = l.wait;
                    a.backend_xmin = l.backend_xmin;
                } else if a.gathering == Some(false) {
                    a.wait = Some(("IPC", "ExecuteGather"));
                }
                a
            })
            .collect();
        v.sort_by_key(|a| a.pid);
        v
    }

    fn has_backend(&self, pid: i32) -> bool {
        self.backends.lock().contains_key(&pid)
    }

    fn statements_running(&self) -> usize {
        self.backends.lock().values().filter(|b| runs_statement(b)).count()
    }

    fn start_parallel_workers(&self, leader: i32, n: usize, max_workers: usize, participating: bool, rels: Arc<[u32]>) -> Vec<i32> {
        let mut backends = self.backends.lock();
        let Some(l) = backends.get_mut(&leader) else { return Vec::new() };
        let la = {
            let mut a = l.activity.lock();
            a.gathering = Some(participating);
            a.clone()
        };
        let database = l.database;
        let running = backends.values().filter(|b| b.activity.lock().leader_pid.is_some()).count();
        let now = crate::types::datetime::Clock::system().now();
        let mut pids = Vec::new();
        for _ in 0..n.min(max_workers.saturating_sub(running)) {
            let pid = self.next_pid.fetch_add(1, Ordering::Relaxed);
            // (ParallelWorkerMain: InitPostgres's transaction, the one restoring the
            // leader's libraries and settings, then the parallel one.)
            let Some(proc) = self.procs.try_assign(crate::txn::procs::ProcKind::BgWorker, pid) else { break };
            proc.end();
            proc.begin();
            proc.end();
            proc.begin();
            let activity = Activity {
                pid,
                database: la.database.clone(),
                user: la.user.clone(),
                application_name: la.application_name.clone(),
                backend_start: now,
                xact_start: Some(now),
                query_start: Some(now),
                state_change: Some(now),
                state: "active".into(),
                query: la.query.clone(),
                backend_type: Some("parallel worker"),
                proc_number: Some(proc.number()),
                leader_pid: Some(leader),
                worker_rels: Some(rels.clone()),
                ..Activity::default()
            };
            let terminated = Arc::new(AtomicBool::new(false));
            backends.insert(pid, Backend { key: CancelKey::NONE, database, instance: None, cancel: None, socket: None, terminated, activity: Arc::new(Mutex::new(activity)), proc: Some(proc), reads: Default::default() });
            pids.push(pid);
        }
        pids
    }

    fn end_parallel_workers(&self, leader: i32, pids: &[i32]) {
        let mut backends = self.backends.lock();
        for p in pids {
            backends.remove(p);
        }
        if let Some(l) = backends.get_mut(&leader) {
            l.activity.lock().gathering = None;
        }
    }

    fn cancel_backend(&self, pid: i32) -> bool {
        match self.backends.lock().get(&pid) {
            Some(b) => {
                if let Some(c) = &b.cancel {
                    c.store(true, Ordering::Relaxed);
                    crate::txn::locks::interrupt(c);
                }
                true
            }
            None => false,
        }
    }

    fn is_stopping(&self) -> bool {
        Engine::is_stopping(self)
    }

    fn terminate_backend(&self, pid: i32) -> bool {
        match self.backends.lock().get(&pid) {
            Some(b) => {
                Self::terminate(b);
                true
            }
            None => false,
        }
    }

    fn create_database(
        &self,
        name: &str,
        owner: &str,
        template: Option<&str>,
        locale: &DbLocale,
        options: DbOptions,
    ) -> Result<()> {
        if self.entry(name).is_some() {
            return Err(Error::new(
                code::DUPLICATE_DATABASE,
                format!("database \"{name}\" already exists"),
            ));
        }
        let t = template.unwrap_or("template1");
        let src = self.entry(t).ok_or_else(|| {
            Error::new(code::INVALID_CATALOG_NAME, format!("template database \"{t}\" does not exist"))
        })?;
        // Built-in templates bootstrap fresh storage, but a pending
        // prepared transaction still prevents using one as the source.
        let bootstrap = matches!(t, "template0" | "template1");
        if let Some(e) = self.twophase.why_shut(src.oid) {
            return Err(e);
        }
        if (!bootstrap || self.twophase.in_database(src.oid) != 0)
            && let (n, p) = self.count_other_backends(src.oid)
            && n + p > 0
        {
            let mut err = Self::busy_with(t, n, p);
            err.message = format!("source database \"{t}\" is being accessed by other users");
            return Err(err);
        }
        let oid = self.oids.take(0, 1);
        let dir = self.db_dir(oid);
        if !bootstrap {
            // A copy of a quiet database: its files are complete once it's closed (and stay
            // so while it is kept closed).
            let _closed = self.close_now(src.oid, |n| Self::source_busy(t, n))?;
            copy_dir(&self.db_dir(src.oid), &dir, self.opts.sync)?;
        } else {
            // Bootstrap now; it gets the cluster-wide catalogs when it's first opened.
            let store = Store::open(&dir, self.store_options(oid))?;
            let db = Database::open(name, oid, store, owner)?;
            db.store.close()?;
        }
        let mut r = self.registry.lock();
        // (Another session may have taken the name while the files were copied.)
        if let Err(e) = Self::name_free(&r, name) {
            drop(r);
            let _ = crate::storage::durable::remove_dir_all(&dir);
            return Err(e);
        }
        let mut entry = DbEntry {
            name: name.into(),
            oid,
            owner: owner.into(),
            allow_connections: true,
            locale: Some(locale.clone()),
            is_template: None,
            conn_limit: DATCONNLIMIT_UNLIMITED,
            min_mxid: None,
        };
        entry.set_options(options);
        r.databases.push(entry);
        self.save(&r)
    }

    fn database_locale(&self, name: &str) -> Option<DbLocale> {
        self.entry(name).map(|e| e.locale())
    }

    fn set_database_collversion(&self, name: &str, version: Option<String>) -> Result<()> {
        let mut r = self.registry.lock();
        if let Some(d) = r.databases.iter_mut().find(|d| d.name == name) {
            d.locale = Some(DbLocale {
                collversion: version,
                ..d.locale()
            });
        }
        self.save(&r)
    }

    fn server_config(&self) -> Option<&crate::sysconf::ServerConfig> {
        Some(&self.conf)
    }

    fn command_line(&self) -> Vec<(String, String)> {
        self.argv.clone()
    }

    fn drop_database(&self, oid: u32, force: bool, current: u32) -> Result<()> {
        let entry = self.entry_of(oid)?;
        let name = entry.name.as_str();
        // dropDatabaseDependencies, DeleteSharedComments: what refers to it goes from the
        // cluster-wide catalogs too, last.
        let forget = |s: &mut SharedCatalog| {
            let n = s.comments.len() + s.acls.len() + s.role_settings.len();
            s.comments.retain(|c| c.0 != entry.oid);
            s.acls.retain(|a| !(a.class == 1262 && a.oid == entry.oid));
            s.role_settings.retain(|x| x.database.as_deref() != Some(name));
            s.databases.remove(&entry.oid).is_some() || n != s.comments.len() + s.acls.len() + s.role_settings.len()
        };
        let shared = self.registry.lock().shared.as_deref().cloned();
        if shared.is_some_and(|mut s| forget(&mut s)) {
            self.changeable(Some(entry.oid))?;
        }
        // (dropdb: a template is dropped only once it is no longer marked one.)
        if entry.options().is_template {
            return Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                "cannot drop a template database",
            ));
        }
        if oid == current {
            return Err(Error::new(
                code::OBJECT_IN_USE,
                "cannot drop the currently open database",
            ));
        }
        self.wait_settled(entry.oid);
        // (Its prepared transactions can't be read: they go with it. There is nobody there, and no other way.)
        let shut = self.twophase.why_shut(entry.oid).is_some();
        let prepared = self.twophase.in_database(entry.oid);
        if force && prepared > 0 && !shut {
            // TerminateOtherDBBackends.
            return Err(Error::new(
                code::OBJECT_IN_USE,
                format!("database \"{name}\" is being used by prepared transactions"),
            )
            .detail(Self::prepared_detail(prepared)));
        }
        if force {
            for pid in self.sessions_on(entry.oid, None) {
                self.terminate_backend(pid);
            }
        }
        if !shut
            && let (n, p) = self.count_other_backends(entry.oid)
            && n + p > 0
        {
            return Err(Self::busy_with(name, n, p));
        }
        let closed = self.close_now(entry.oid, |n| Self::busy(name, n))?;
        {
            let mut r = self.registry.lock();
            r.databases.retain(|d| d.oid != entry.oid);
            r.changing = r.changing.filter(|c| c.db != entry.oid);
            r.prepared_dbs.remove(&entry.oid);
            self.save(&r)?;
        }
        self.twophase.dropped(entry.oid, &self.xids);
        self.open.lock().kept.remove(&entry.oid);
        let _ = crate::storage::durable::remove_dir_all(&self.db_dir(entry.oid));
        drop(closed);
        self.publish(forget)
    }

    fn open_shut(&self, db: u32) -> Result<()> {
        self.open_db(&self.entry_of(db)?).map(|_| ())
    }

    fn rename_database(&self, oid: u32, to: &str) -> Result<()> {
        self.changeable(None)?;
        let entry = self.entry_of(oid)?;
        let from = entry.name.as_str();
        if self.entry(to).is_some() {
            return Err(Error::new(
                code::DUPLICATE_DATABASE,
                format!("database \"{to}\" already exists"),
            ));
        }
        if let Some(e) = self.twophase.why_shut(entry.oid) {
            return Err(e);
        }
        if let (n, p) = self.count_other_backends(entry.oid)
            && n + p > 0
        {
            return Err(Self::busy_with(from, n, p));
        }
        let closed = self.close_now(entry.oid, |n| Self::busy(from, n))?;
        let mut r = self.registry.lock();
        Self::name_free(&r, to)?;
        if let Some(d) = r.databases.iter_mut().find(|d| d.oid == entry.oid) {
            d.name = to.to_string();
        }
        self.save(&r)?;
        drop(r);
        drop(closed);
        // pg_db_role_setting refers to it by name here.
        self.publish(|s| {
            let mut changed = false;
            for x in s
                .role_settings
                .iter_mut()
                .filter(|x| x.database.as_deref() == Some(from))
            {
                x.database = Some(to.to_string());
                changed = true;
            }
            changed
        })
    }

    fn start_time(&self) -> i64 {
        self.started
    }

    fn database_size(&self, name: &str) -> Option<i64> {
        let e = self.entry(name)?;
        Some(dir_size(&self.db_dir(e.oid)) as i64)
    }

    fn lock_shared(&self, txn: &mut crate::txn::TxnState, key: &[u8], mode: crate::txn::locks::LockMode) -> Result<()> {
        self.shared_objects.lock(txn, key, mode)?;
        if mode > crate::txn::locks::LockMode::RowExclusive {
            // (A transaction of another database let its lock go as that committed, and what it did to
            // the cluster-wide catalogs is on its way into this one.)
            drop(self.shared_lock.lock());
            txn.accept_catalog()?;
        }
        Ok(())
    }

    fn commit_in(&self, txn: &mut Txn) -> Result<u64> {
        // (Dropped before a build that locks them held it off: what it made would be nobody's.)
        if let Some(r) = txn.needs_roles.iter().find(|r| !txn.db.with_catalog(|c| c.roles.contains_key(r))) {
            return Err(Error::new(code::SERIALIZATION_FAILURE, "could not serialize access due to concurrent update")
                .detail(format!("Role {r}, which the prepared transaction refers to, was dropped.")));
        }
        let Some(cat) = txn.changed_catalog().filter(|_| !txn.publish) else {
            return txn.commit_in();
        };
        // (Its locks in the other databases go once those have what it changed; not if it goes on,
        // prepared.)
        let holds = std::mem::take(&mut txn.shared_holds);
        let r = self.commit_changed(txn, cat);
        if r.is_err() {
            txn.shared_holds = holds;
        }
        r
    }

    fn opened_databases(&self) -> Vec<Arc<Database>> {
        self.open.lock().dbs.values().cloned().collect()
    }

    fn locking_databases(&self) -> Vec<Arc<Database>> {
        self.shared_objects.databases()
    }

    fn set_wait(&self, pid: i32, event: Option<(&'static str, &'static str)>) {
        self.set_activity(pid, |a| a.wait = event);
    }

    fn set_backend_xmin(&self, pid: i32, xmin: u64) {
        self.set_activity(pid, |a| a.backend_xmin = Some(xmin));
    }

    fn db_stats(&self, oid: u32) -> Option<crate::exec::pgstat::DbEntry> {
        let open = self.open.lock();
        if let Some(k) = open.kept.get(&oid) {
            return Some(k.db.clone());
        }
        let db = open.dbs.get(&oid).or(open.opening.get(&oid).and_then(Option::as_ref)).cloned();
        drop(open);
        db.map(|db| crate::exec::pgstat::db_entry(&db))
    }

    fn other_databases(&self, current: u32, look: &mut dyn FnMut(u32, &str, Option<&Arc<Database>>)) {
        let entries = self.registry.lock().databases.clone();
        // (Not one that a DROP DATABASE didn't finish.)
        for mut e in entries.into_iter().filter(|e| e.oid != current && !e.options().is_invalid()) {
            loop {
                let err = match self.open_db(&e) {
                    Ok(db) => break look(e.oid, &e.name, Some(&db)),
                    Err(err) => err,
                };
                // (Nobody can connect to one whose default collation doesn't open, but its catalog can be read.
                // Open to nobody else, and closed after the look.)
                match self.claim_open(&e) {
                    Ok(Claim::Open(db)) => break look(e.oid, &e.name, Some(&db)),
                    Ok(Claim::Mine(_opening)) => {
                        if let Ok(db) = self.open_store(&e) {
                            break look(e.oid, &e.name, Some(&db));
                        }
                    }
                    Err(_) => {}
                }
                // (Dropped since the list was read, or being dropped: it has nothing. Renamed: again.)
                match self.registry.lock().databases.iter().find(|d| d.oid == e.oid && !d.options().is_invalid()) {
                    Some(now) if now.name != e.name => e = now.clone(),
                    Some(_) => {
                        warn!(database = %e.name, error = %err, "opening database failed");
                        break look(e.oid, &e.name, None);
                    }
                    None => break,
                }
            }
        }
    }
}
