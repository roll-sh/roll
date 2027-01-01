//! Run-time parameters (GUCs): `SET`, `SHOW`, `current_setting`, `set_config`, `SET LOCAL`.
//!
//! Every parameter Postgres 18 has is described by `gucs.tsv` (its `pg_settings` row: type,
//! unit, context, range, enum values, defaults, flags). Values are kept as strings in the
//! parameter's base unit; SET inside a transaction goes on a per-parameter stack by
//! (sub)transaction nest level, undone or merged at savepoint and transaction end the way
//! `AtEOXact_GUC` does.

use super::identity::{Identity, Kept, guarded};
use crate::error::{Error, Result, code, internal};
use crate::txn::limits::Limits;
use crate::types::datetime::TimeZone;
use crate::types::text::{FormatCtx, IntervalStyle};
use crate::{bail, err};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// The unit an integer or real parameter's value is kept in.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Unit {
    None,
    Bytes,
    Kb,
    Mb,
    /// 8kB blocks (BLCKSZ and XLOG_BLCKSZ).
    Blocks,
    Ms,
    S,
    Min,
}

impl Unit {
    fn parse(s: &str) -> Unit {
        match s {
            "B" => Unit::Bytes,
            "kB" => Unit::Kb,
            "MB" => Unit::Mb,
            "8kB" => Unit::Blocks,
            "ms" => Unit::Ms,
            "s" => Unit::S,
            "min" => Unit::Min,
            _ => Unit::None,
        }
    }

    fn name(self) -> Option<&'static str> {
        Some(match self {
            Unit::None => return None,
            Unit::Bytes => "B",
            Unit::Kb => "kB",
            Unit::Mb => "MB",
            Unit::Blocks => "8kB",
            Unit::Ms => "ms",
            Unit::S => "s",
            Unit::Min => "min",
        })
    }

    fn is_memory(self) -> bool {
        matches!(self, Unit::Bytes | Unit::Kb | Unit::Mb | Unit::Blocks)
    }

    /// `memory_unit_conversion_table` / `time_unit_conversion_table` for this base unit:
    /// (unit, multiplier to the base unit), largest first.
    fn table(self) -> Vec<(&'static str, f64)> {
        let mem = |base: f64| {
            vec![
                ("TB", 1024.0 * 1024.0 * 1024.0 * 1024.0 / base),
                ("GB", 1024.0 * 1024.0 * 1024.0 / base),
                ("MB", 1024.0 * 1024.0 / base),
                ("kB", 1024.0 / base),
                ("B", 1.0 / base),
            ]
        };
        let time = |base: f64| {
            vec![
                ("d", 86_400_000.0 / base),
                ("h", 3_600_000.0 / base),
                ("min", 60_000.0 / base),
                ("s", 1000.0 / base),
                ("ms", 1.0 / base),
                ("us", 0.001 / base),
            ]
        };
        match self {
            Unit::None => Vec::new(),
            Unit::Bytes => mem(1.0),
            Unit::Kb => mem(1024.0),
            Unit::Mb => mem(1024.0 * 1024.0),
            Unit::Blocks => mem(8192.0),
            Unit::Ms => time(1.0),
            Unit::S => time(1000.0),
            Unit::Min => time(60_000.0),
        }
    }

    fn hint(self) -> &'static str {
        if self.is_memory() {
            "Valid units for this parameter are \"B\", \"kB\", \"MB\", \"GB\", and \"TB\"."
        } else {
            "Valid units for this parameter are \"us\", \"ms\", \"s\", \"min\", \"h\", and \"d\"."
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Str,
    Bool,
    Int(Unit),
    Real(Unit),
    Enum(&'static [&'static str]),
}

/// `GucContext`: when a parameter may change.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Context {
    Internal,
    Postmaster,
    Sighup,
    SuBackend,
    Backend,
    Superuser,
    User,
}

impl Context {
    fn parse(s: &str) -> Context {
        match s {
            "internal" => Context::Internal,
            "postmaster" => Context::Postmaster,
            "sighup" => Context::Sighup,
            "superuser-backend" => Context::SuBackend,
            "backend" => Context::Backend,
            "superuser" => Context::Superuser,
            _ => Context::User,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Context::Internal => "internal",
            Context::Postmaster => "postmaster",
            Context::Sighup => "sighup",
            Context::SuBackend => "superuser-backend",
            Context::Backend => "backend",
            Context::Superuser => "superuser",
            Context::User => "user",
        }
    }
}

struct Def {
    name: &'static str,
    /// The value a session starts with (reset_val of an initdb'd server).
    default: &'static str,
    boot: &'static str,
    kind: Kind,
    context: Context,
    category: &'static str,
    desc: &'static str,
    extra_desc: &'static str,
    /// Range of an integer or real parameter, and how pg_settings shows it.
    min: f64,
    max: f64,
    min_s: &'static str,
    max_s: &'static str,
    /// pg_settings_get_flags.
    flags: &'static [&'static str],
    /// pg_settings.source when the session hasn't changed it.
    source: &'static str,
    /// An extension library's parameter (`ext_gucs.tsv`): the library's prefix. A session
    /// has it once it has loaded the library.
    module: Option<&'static str>,
}

impl Def {
    fn flag(&self, f: &str) -> bool {
        self.flags.contains(&f)
    }
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// FxHash over a name's bytes: parameter names are short, so this beats SipHash by a lot on
/// the lookups every statement makes.
#[derive(Clone, Copy, Default)]
struct NameHasher(u64);

impl std::hash::Hasher for NameHasher {
    fn write(&mut self, bytes: &[u8]) {
        let mut add = |w: u64| {
            self.0 = (self.0.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        };
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            add(u64::from_le_bytes(*w));
        }
        if !rest.is_empty() {
            let mut w = [0u8; 8];
            w[..rest.len()].copy_from_slice(rest);
            add(u64::from_le_bytes(w) ^ ((rest.len() as u64) << 59));
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type NameMap<V> = HashMap<String, V, std::hash::BuildHasherDefault<NameHasher>>;

/// Longer than every built-in parameter's name (`find` folds case into a buffer this big).
const MAX_NAME: usize = 64;

struct Table {
    defs: Vec<Def>,
    /// Each parameter by its lower-case and its canonical name (and `names`, which is
    /// client_encoding).
    by_name: HashMap<&'static str, usize, std::hash::BuildHasherDefault<NameHasher>>,
}

fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| {
        let mut defs = Vec::new();
        let builtin = include_str!("gucs.tsv").lines().map(|l| (l, false));
        let modules = include_str!("ext_gucs.tsv").lines().map(|l| (l, true));
        for (line, module) in builtin.chain(modules) {
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            let f: Vec<String> = line.split('\t').map(unescape).collect();
            let s = |i: usize| leak(f.get(i).cloned().unwrap_or_default());
            let unit = Unit::parse(&f[2]);
            let kind = match f[1].as_str() {
                "bool" => Kind::Bool,
                "integer" => Kind::Int(unit),
                "real" => Kind::Real(unit),
                "enum" => {
                    let vals: Vec<&'static str> =
                        f[9].split(',').map(|v| leak(v.to_string())).collect();
                    Kind::Enum(Box::leak(vals.into_boxed_slice()))
                }
                _ => Kind::Str,
            };
            let flags: Vec<&'static str> = f[12]
                .split(',')
                .filter(|v| !v.is_empty())
                .map(|v| leak(v.to_string()))
                .collect();
            defs.push(Def {
                name: s(0),
                kind,
                context: Context::parse(&f[3]),
                category: s(4),
                desc: s(5),
                extra_desc: s(6),
                min: f[7].parse().unwrap_or(f64::MIN),
                max: f[8].parse().unwrap_or(f64::MAX),
                min_s: s(7),
                max_s: s(8),
                boot: s(10),
                default: s(11),
                flags: Box::leak(flags.into_boxed_slice()),
                source: s(13),
                module: module.then(|| leak(f[0].split('.').next().unwrap_or("").to_string())),
            });
        }
        // (By name, as pg_settings lists them: the libraries' among the built-ins.)
        defs.sort_by_key(|d| d.name.to_ascii_lowercase());
        let mut by_name: HashMap<&'static str, usize, _> = HashMap::default();
        for (i, d) in defs.iter().enumerate() {
            debug_assert!(d.name.len() <= MAX_NAME);
            by_name.insert(leak(d.name.to_ascii_lowercase()), i);
            by_name.insert(d.name, i);
        }
        // `SET NAMES`: a name Postgres maps to another.
        if let Some(&i) = by_name.get("client_encoding") {
            by_name.insert("names", i);
        }
        Table { defs, by_name }
    })
}

/// The built-in parameter `name` (any case): not an extension library's.
fn find(name: &str) -> Option<&'static Def> {
    find_any(name).filter(|d| d.module.is_none())
}

/// The prefixes library `lib` reserves when it defines parameters (`ext_gucs.tsv`): its
/// name, or (pgvector's `vector`, whose _PG_init defines hnsw's then ivfflat's) others.
fn module_prefixes(lib: &str) -> Vec<&'static str> {
    let one = [lib];
    let names: &[&str] = if lib == "vector" { &["hnsw", "ivfflat"] } else { &one };
    names
        .iter()
        .filter_map(|n| table().defs.iter().filter_map(|d| d.module).find(|m| m == n))
        .collect()
}

/// The parameter `name` (any case), an extension library's too, without allocating.
fn find_any(name: &str) -> Option<&'static Def> {
    let t = table();
    if let Some(&i) = t.by_name.get(name) {
        return Some(&t.defs[i]);
    }
    let b = name.as_bytes();
    if b.len() > MAX_NAME || !b.iter().any(u8::is_ascii_uppercase) {
        return None;
    }
    let mut buf = [0u8; MAX_NAME];
    for (o, c) in buf.iter_mut().zip(b) {
        *o = c.to_ascii_lowercase();
    }
    let folded = std::str::from_utf8(&buf[..b.len()]).ok()?;
    t.by_name.get(folded).map(|&i| &t.defs[i])
}

/// Whether `name` is a built-in parameter (not a custom `prefix.name` one).
pub fn is_builtin(name: &str) -> bool {
    find(name).is_some()
}

/// Parameters reported to the client in ParameterStatus when they change.
/// (In the order PostgreSQL 18.6 reports them as a session starts: BeginReportingGUCOptions
/// walks its GUC hash table.)
pub const REPORTED: &[&str] = &[
    "in_hot_standby",
    "integer_datetimes",
    "TimeZone",
    "IntervalStyle",
    "search_path",
    "is_superuser",
    "application_name",
    "default_transaction_read_only",
    "scram_iterations",
    "DateStyle",
    "standard_conforming_strings",
    "session_authorization",
    "client_encoding",
    "server_version",
    "server_encoding",
];

/// What a SET at some nest level did (`GucStackState`).
#[derive(Clone, Copy, Debug, PartialEq)]
enum StackState {
    /// A function's SET clause: restored when the function ends.
    Save,
    Set,
    Local,
    SetLocal,
}

/// A parameter's value saved when it was first changed at a nest level (`GucStack`).
#[derive(Clone, Debug)]
struct Stacked {
    level: usize,
    state: StackState,
    /// The value before this level changed it (None: not set in the session).
    prior: Option<String>,
    /// SET LOCAL after SET at the same level: the value SET gave.
    masked: Option<String>,
    /// When the parameter was stacked (`Settings::stacked`): AtEOXact_GUC restores the
    /// latest first (guc_stack_list), which orders their ParameterStatus.
    seq: u64,
}

/// The parameters Postgres marks GUC_IS_NAME: a value is truncated to NAMEDATALEN - 1 bytes.
const IS_NAME: &[&str] = &[
    "application_name",
    "cluster_name",
    "default_table_access_method",
    "default_tablespace",
    "role",
    "session_authorization",
];

thread_local! {
    /// The truncation NOTICEs of GUC_IS_NAME values set on this thread, until the session
    /// sends them (`take_name_notices`).
    static NAME_NOTICES: std::cell::RefCell<Vec<crate::error::Error>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The truncation NOTICEs of GUC_IS_NAME values set since the last call.
pub fn take_name_notices() -> Vec<crate::error::Error> {
    NAME_NOTICES.with(|n| std::mem::take(&mut *n.borrow_mut()))
}

#[derive(Clone, Debug)]
pub struct Settings {
    /// Values set in the session, by canonical name (a custom parameter's in lower case).
    values: NameMap<String>,
    /// Per-role / per-database defaults applied at login (what RESET returns to).
    defaults: NameMap<String>,
    /// The cluster's postgresql.conf values that differ from `gucs.tsv`'s (what initdb's
    /// locale options wrote: lc_messages, lc_monetary, lc_numeric, lc_time).
    config: NameMap<String>,
    /// Saved values by nest level, per parameter (only while a transaction is open).
    stack: NameMap<Vec<Stacked>>,
    /// How many stack entries have been made (`Stacked::seq`).
    stacked: u64,
    /// The current (sub)transaction nest level: 1 in a transaction, +1 per savepoint.
    level: usize,
    /// Prefixes reserved by loaded modules (`MarkGUCPrefixReserved`).
    reserved: Vec<&'static str>,
    /// Names whose value changed since the last report (for ParameterStatus).
    pub changed: Vec<String>,
    /// The values last reported to the client (ReportGUCOption's last_reported).
    pub(crate) reported: std::collections::HashMap<String, String>,
    /// What every statement derives from the settings, built on first use and dropped when
    /// a value changes (see `touched`).
    derived: DerivedCache,
    /// Effective stats_fetch_consistency and its assignment generation.
    stats_fetch: (u8, u64),
    /// The open transaction's (`start_limits`).
    limits: OwnLimits,
    /// The values `start_transaction` set (of `TXN_START`'s parameters) and its nest level,
    /// while nothing else has needed them in `values` or the stack: the transaction's reads
    /// take them from here (`txn_value`), and its end just clears them. A transaction starts
    /// and ends with no map entry made and removed; what reads `values` or changes them
    /// moves them there first (`stack_txn_start`).
    txn_view: Option<([&'static str; 2], usize)>,
    /// The values those SET LOCALs replaced, and their nest level, once they are in `values`:
    /// the GUC stack entries they make, until something needs them there (`stack_txn_start`).
    txn_start: Option<(usize, [Option<String>; 2])>,
    /// The configuration files' values as of the last reload this session took
    /// (`adopt_file_layer`): below role / database defaults and `config`, above the built-in
    /// defaults (PGC_S_FILE).
    file: Arc<crate::sysconf::Loaded>,
    /// The parameters `config` holds from the server's command line (source "command line").
    argv: Vec<&'static str>,
    /// postmaster parameters this session found changed in the files (reading
    /// pg_file_settings marks them, as ProcessConfigFile does): pending_restart.
    pending: Vec<&'static str>,
    /// The `defaults` the client's startup packet gave (source "client").
    client: Vec<String>,
    /// Parameters the session set, in the order each left its default (guc_nondef_list's
    /// tail: a RESET or an abort back to the default takes it out). RESET ALL resets them in
    /// that order, after the ones not at their defaults from the start (`reset_rank`).
    order: Vec<String>,
    /// The client is connected over TCP (not a Unix socket or embedded): the keepalive
    /// settings at 0 show the socket's own values.
    pub tcp: bool,
    /// Placeholders with a value, or one a transaction's end goes back to, of who may not set superusers'
    /// parameters: the library that defines one as such doesn't take it (`reserve_prefix`; a placeholder's
    /// scontext and srole).
    doubtful: std::collections::HashSet<String>,
    /// Likewise those whose default, which RESET goes back to, is such a value: a startup option (reset_scontext,
    /// reset_srole).
    doubtful_defaults: std::collections::HashSet<String>,
    /// Security-restricted operations under way (`restrict_search_path`).
    restricted: usize,
}

/// The kernel's keepalive values a new TCP socket has (idle, interval, count): what
/// pq_getkeepalivesidle and friends read with getsockopt when the setting is 0.
fn os_keepalives() -> [i64; 3] {
    static K: std::sync::OnceLock<[i64; 3]> = std::sync::OnceLock::new();
    *K.get_or_init(|| {
        let read = |f: &str, d: i64| {
            std::fs::read_to_string(format!("/proc/sys/net/ipv4/{f}")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(d)
        };
        [read("tcp_keepalive_time", 7200), read("tcp_keepalive_intvl", 75), read("tcp_keepalive_probes", 9)]
    })
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            values: NameMap::default(),
            defaults: NameMap::default(),
            config: NameMap::default(),
            stack: NameMap::default(),
            stacked: 0,
            level: 1,
            reserved: Vec::new(),
            changed: Vec::new(),
            reported: Default::default(),
            derived: DerivedCache::default(),
            stats_fetch: (1, 0),
            limits: OwnLimits::default(),
            txn_view: None,
            txn_start: None,
            file: crate::sysconf::Loaded::empty(),
            argv: Vec::new(),
            pending: Vec::new(),
            client: Vec::new(),
            order: Vec::new(),
            tcp: false,
            doubtful: Default::default(),
            doubtful_defaults: Default::default(),
            restricted: 0,
        }
    }
}

/// Settings every statement reads, computed once per change of the settings (a session
/// that SETs nothing builds them once).
#[derive(Clone)]
struct Derived {
    /// Unique in the process for this set of values: what was derived from other values has
    /// another (caches of what the settings shape compare it).
    generation: u64,
    /// The values themselves (`values_key`).
    values_key: Arc<ValuesKey>,
    /// `format_ctx` (without a clock or names).
    fmt: FormatCtx,
    lex: crate::sql::scs::LexOpts,
    /// `statement_timeout` and `max_stack_depth` (ms, kB).
    statement_timeout: i64,
    max_stack_depth: i64,
    /// `search_path` split into schema names (None: `$user`).
    search_path: Vec<Option<String>>,
    /// The roles `role` and `session_authorization` are (`acting_as`).
    role: Option<u32>,
    session: Option<u32>,
    /// `session_search_path`'s last answer.
    path_memo: PathMemo,
    /// A new transaction's characteristics (`default_transaction_isolation`, `…_read_only`),
    /// and `lock_timeout` (ms).
    default_txn: (crate::txn::Isolation, bool),
    lock_timeout: i64,
    /// `track_counts` is on; `session_replication_role` is `replica` (read for every row
    /// written).
    track_counts: bool,
    replica_role: bool,
    /// stats_fetch_consistency (read for every statistics function call): 0 none, 1 cache,
    /// 2 snapshot.
    stats_fetch: u8,
    /// log_statement, log_duration, log_min_duration_statement / _sample ask for statement
    /// or duration lines (else the server skips that work per statement).
    logs_statements: bool,
    /// log_lock_waits or auto_explain.log_nested_statements: a statement then carries its log
    /// context (`log::set_backend`), for the lock manager and nested statements.
    logs_inside: bool,
    /// The planner's settings (`paths::Gucs::read`, `parallel::ParCfg::read`), read on first
    /// use: every planning pass and cost estimate asks for them.
    planner: std::sync::OnceLock<(crate::sql::paths::Gucs, crate::sql::paths::parallel::ParCfg)>,
    /// The joins' settings (`joins::JoinGucs::read`), read on first use as `planner` is.
    joins: std::sync::OnceLock<crate::sql::joins::JoinGucs>,
    /// What every call of a function reads, read on first use as `planner` is.
    calls: std::sync::OnceLock<Calls>,
    /// parallel_leader_participation off: a Gather's part runs in the workers alone, whose
    /// locks end with them (`exec::parallel_part`).
    workers_alone: bool,
    /// debug_parallel_query on, with max_parallel_workers above 0 (`forced_parallel`).
    forced_parallel: bool,
    /// What every message or statement reads (`Settings::hot`).
    hot: Hot,
}

/// The settings a function's call reads, by value: worked out once per change of the settings, not looked up by name for each call.
#[derive(Clone, Copy)]
pub(crate) struct Calls {
    /// track_functions: whether calls of functions in a procedural language are counted, and of those in SQL and C.
    pub track_pl: bool,
    pub track_all: bool,
    pub extra: ExtraChecks,
    /// plpgsql.check_asserts.
    pub asserts: bool,
}

/// `plpgsql.extra_errors` / `plpgsql.extra_warnings`: for each check, `Some(true)` when it's an error, `Some(false)` when a warning.
#[derive(Clone, Copy)]
pub(crate) struct ExtraChecks {
    pub shadowed_variables: Option<bool>,
    pub too_many_rows: Option<bool>,
    pub strict_multi_assignment: Option<bool>,
}

impl ExtraChecks {
    fn read(s: &Settings) -> ExtraChecks {
        let has = |name: &str, check: &str| {
            let v = s.get_str(name).unwrap_or_default();
            v.eq_ignore_ascii_case("all") || v.split(',').any(|t| t.trim().trim_matches('"').eq_ignore_ascii_case(check))
        };
        let level = |check: &str| {
            if has("plpgsql.extra_errors", check) {
                Some(true)
            } else if has("plpgsql.extra_warnings", check) {
                Some(false)
            } else {
                None
            }
        };
        ExtraChecks {
            shadowed_variables: level("shadowed_variables"),
            too_many_rows: level("too_many_rows"),
            strict_multi_assignment: level("strict_multi_assignment"),
        }
    }
}

/// The settings every protocol message or statement reads, by value: worked out once per
/// change of the settings instead of looked up by name each time.
#[derive(Clone)]
pub struct Hot {
    /// idle_session_timeout, idle_in_transaction_session_timeout, transaction_timeout,
    /// deadlock_timeout (ms).
    pub idle_session_timeout: i64,
    pub idle_in_transaction_timeout: i64,
    pub transaction_timeout: i64,
    pub deadlock_timeout: i64,
    /// track_activity_query_size (bytes).
    pub activity_query_size: usize,
    /// row_security isn't off.
    pub row_security: bool,
    /// plan_cache_mode: None auto, Some(true) force_custom_plan, Some(false)
    /// force_generic_plan.
    pub force_custom: Option<bool>,
    /// synchronous_commit off: commits return before their WAL fsync, which the WAL writer
    /// does every wal_writer_delay (ms).
    pub async_commit: Option<u64>,
    pub(crate) commit_delay: u32,
    pub(crate) commit_siblings: u32,
    /// default_transaction_deferrable.
    pub default_deferrable: bool,
    /// application_name, as SHOW gives it.
    pub application_name: String,
    /// max_parallel_workers and max_parallel_workers_per_gather (their defaults when
    /// unparsable).
    pub parallel_workers: (usize, usize),
    /// min_parallel_table_scan_size and min_parallel_index_scan_size, in pages (their
    /// defaults when unparsable).
    pub min_parallel_pages: (f64, f64),
}

/// A session's search path (`session_search_path`) for a `$user` and proc array slot: what every
/// statement looks names up in, worked out once per change of the settings, user or slot.
#[derive(Default)]
struct PathMemo(parking_lot::Mutex<Option<(String, i32, crate::catalog::names::RawPath)>>);

impl Clone for PathMemo {
    fn clone(&self) -> Self {
        PathMemo::default()
    }
}

#[derive(Clone, Default)]
struct DerivedCache(OnceLock<Box<Derived>>);

/// The settings' values set in a session or by its role / database defaults, by canonical
/// name, sorted (`Settings::values_key`); the rest have their built-in defaults.
#[derive(Debug, PartialEq, Eq)]
pub struct ValuesKey(Vec<(String, String)>);

impl std::fmt::Debug for DerivedCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DerivedCache")
    }
}

/// The `Limits` these settings write. A copy of the settings has its own: what is tried on it (`set_saved`) isn't the
/// transaction's.
#[derive(Debug, Default)]
struct OwnLimits(Arc<Limits>);

impl Clone for OwnLimits {
    fn clone(&self) -> Self {
        OwnLimits::default()
    }
}

/// Parameters every transaction sets and resets (`txn_settings`) that nothing in `Derived`
/// reads: changing them keeps the cache.
const NOT_DERIVED: &[&str] = &[
    "transaction_isolation",
    "transaction_read_only",
    "transaction_deferrable",
];

/// What a transaction's start sets (`start_transaction`).
const TXN_START: [&str; 2] = ["transaction_isolation", "transaction_read_only"];

pub fn canonical_name(name: &str) -> String {
    match find(name) {
        Some(d) => d.name.to_string(),
        None => name.to_ascii_lowercase(),
    }
}

/// `parse_bool_with_len`.
pub(crate) fn parse_bool(v: &str) -> Option<bool> {
    let l = v.to_ascii_lowercase();
    let prefix_of = |word: &str, min: usize| l.len() >= min && word.starts_with(l.as_str());
    match l.chars().next()? {
        't' if prefix_of("true", 1) => Some(true),
        'f' if prefix_of("false", 1) => Some(false),
        'y' if prefix_of("yes", 1) => Some(true),
        'n' if prefix_of("no", 1) => Some(false),
        'o' if prefix_of("on", 2) => Some(true),
        'o' if prefix_of("off", 2) => Some(false),
        '1' if l == "1" => Some(true),
        '0' if l == "0" => Some(false),
        _ => None,
    }
}

fn parse_bool_setting(name: &str, v: &str) -> Result<bool> {
    parse_bool(v.trim()).ok_or_else(|| {
        err!(
            INVALID_PARAMETER_VALUE,
            "parameter \"{name}\" requires a Boolean value"
        )
    })
}

/// C's `strtod` on a prefix of `s`: the number and the rest, or None if none.
fn strtod(s: &str) -> Option<(f64, &str)> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    let start = i;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let rest = &s[i..];
    for word in ["infinity", "inf", "nan"] {
        if rest.len() >= word.len() && rest[..word.len()].eq_ignore_ascii_case(word) {
            let v: f64 = match word {
                "nan" => f64::NAN,
                _ => f64::INFINITY,
            };
            let v = if b[start] == b'-' { -v } else { v };
            return Some((v, &rest[word.len()..]));
        }
    }
    let digits_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i == digits_start || (i == digits_start + 1 && b[digits_start] == b'.') {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            i = j;
        }
    }
    s[start..i].parse::<f64>().ok().map(|v| (v, &s[i..]))
}

/// C's `strtol(s, &end, 0)`: decimal, `0x` hex or `0` octal. Err(()) when it overflows.
fn strtol(s: &str) -> Option<(std::result::Result<i64, ()>, &str)> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    let neg = i < b.len() && b[i] == b'-';
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let (radix, mut j) = if b.len() > i + 2
        && b[i] == b'0'
        && (b[i + 1] | 0x20) == b'x'
        && b[i + 2].is_ascii_hexdigit()
    {
        (16, i + 2)
    } else if i < b.len() && b[i] == b'0' {
        (8, i)
    } else {
        (10, i)
    };
    let start = j;
    let mut v: i128 = 0;
    let mut overflow = false;
    while j < b.len() && (b[j] as char).is_digit(radix) {
        v = v * radix as i128 + (b[j] as char).to_digit(radix).unwrap() as i128;
        if v > i64::MAX as i128 + 1 {
            overflow = true;
            v = i64::MAX as i128 + 1;
        }
        j += 1;
    }
    if j == start {
        return None;
    }
    let v = if neg { -v } else { v };
    let r = if overflow || v > i64::MAX as i128 || v < i64::MIN as i128 {
        Err(())
    } else {
        Ok(v as i64)
    };
    Some((r, &s[j..]))
}

/// `convert_to_base_unit`: `value` with `unit` (and only trailing spaces after it) in `base`.
fn convert_to_base_unit(value: f64, unit: &str, base: Unit) -> Option<f64> {
    let unit = unit.trim_end_matches(|c: char| c.is_ascii_whitespace());
    if unit.contains(|c: char| c.is_ascii_whitespace()) {
        return None;
    }
    let table = base.table();
    let i = table.iter().position(|(u, _)| *u == unit)?;
    let mut v = value * table[i].1;
    // A fractional value rounds to a multiple of the next smaller unit, if there is one.
    if let Some((_, next)) = table.get(i + 1) {
        v = (v / next).round_ties_even() * next;
    }
    Some(v)
}

/// `parse_int(..., GUC_UNIT_KB, ...)` for an option given in kilobytes (VACUUM's
/// BUFFER_USAGE_LIMIT): Ok(value) or Err(hint).
pub(crate) fn parse_int_kb(v: &str) -> std::result::Result<i64, Option<&'static str>> {
    parse_int(v, Unit::Kb)
}

/// `parse_int`: Ok(value) or Err(hint).
fn parse_int(v: &str, unit: Unit) -> std::result::Result<i64, Option<&'static str>> {
    let (mut val, mut rest) = match strtol(v) {
        Some((Ok(n), rest)) => (n as f64, rest),
        Some((Err(()), _)) => match strtod(v) {
            Some((f, rest)) => (f, rest),
            None => return Err(None),
        },
        None => (0.0, v),
    };
    if rest.starts_with(['.', 'e', 'E']) || strtol(v).is_none() {
        match strtod(v) {
            Some((f, r)) => {
                val = f;
                rest = r;
            }
            None => return Err(None),
        }
    }
    if val.is_nan() {
        return Err(None);
    }
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if !rest.is_empty() {
        if unit == Unit::None {
            return Err(None);
        }
        val = convert_to_base_unit(val, rest, unit).ok_or(Some(unit.hint()))?;
    }
    let val = val.round_ties_even();
    if val > i32::MAX as f64 || val < i32::MIN as f64 {
        return Err(Some("Value exceeds integer range."));
    }
    Ok(val as i64)
}

/// `parse_real`.
fn parse_real(v: &str, unit: Unit) -> std::result::Result<f64, Option<&'static str>> {
    let Some((mut val, rest)) = strtod(v) else {
        return Err(None);
    };
    if val.is_nan() {
        return Err(None);
    }
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if !rest.is_empty() {
        if unit == Unit::None {
            return Err(None);
        }
        val = convert_to_base_unit(val, rest, unit).ok_or(Some(unit.hint()))?;
    }
    Ok(val)
}

/// C's `%g`.
pub fn format_g(v: f64) -> String {
    if v == 0.0 {
        return if v.is_sign_negative() { "-0" } else { "0" }.into();
    }
    if v.is_nan() {
        return "nan".into();
    }
    if v.is_infinite() {
        return if v < 0.0 { "-inf" } else { "inf" }.into();
    }
    let sci = format!("{v:.5e}");
    let (mant, exp) = sci.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let strip = |s: &str| {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if !(-4..6).contains(&exp) {
        format!(
            "{}e{}{:02}",
            strip(mant),
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        )
    } else {
        strip(&format!("{v:.*}", (5 - exp).max(0) as usize))
    }
}

/// `convert_int_from_base_unit` + `_ShowOption` for an integer with a unit.
fn show_int(v: i64, unit: Unit) -> String {
    if v <= 0 || unit == Unit::None {
        return v.to_string();
    }
    for (u, m) in unit.table() {
        if m <= 1.0 || v % (m as i64) == 0 {
            return format!("{}{u}", (v as f64 / m).round() as i64);
        }
    }
    v.to_string()
}

/// `convert_real_from_base_unit` + `_ShowOption` for a real.
fn show_real(v: f64, unit: Unit) -> String {
    if v <= 0.0 || unit == Unit::None {
        return format_g(v);
    }
    let mut out = (v, "");
    for (u, m) in unit.table() {
        let x = v / m;
        out = (x, u);
        if x > 0.0 && ((x.round() / x) - 1.0).abs() <= 1e-8 {
            break;
        }
    }
    format!("{}{}", format_g(out.0), out.1)
}

/// `valid_custom_variable_name`: two or more simple identifiers separated by dots.
fn valid_custom_name(name: &str) -> bool {
    let (mut saw_sep, mut start) = (false, true);
    for c in name.chars() {
        if c == '.' {
            if start {
                return false;
            }
            saw_sep = true;
            start = true;
        } else if c.is_ascii_alphabetic() || c == '_' || !c.is_ascii() {
            start = false;
        } else if !start && (c.is_ascii_digit() || c == '$') {
        } else {
            return false;
        }
    }
    !start && saw_sep
}

/// DateStyle: a format and/or an order; whichever is left out keeps `current`'s.
fn normalize_datestyle(raw: &str, current: &str) -> Result<String> {
    let mut cur = current.split(',').map(str::trim);
    let (mut style, mut order) = (
        cur.next().unwrap_or("ISO").to_string(),
        cur.next().unwrap_or("MDY").to_string(),
    );
    let (mut have_style, mut have_order) = (false, false);
    for part in raw.split(',').map(|p| p.trim().to_ascii_lowercase()) {
        let conflict = |what: &str| {
            err!(
                INVALID_PARAMETER_VALUE,
                "invalid value for parameter \"DateStyle\": \"{raw}\""
            )
            .detail(format!("Conflicting \"{what}\" specifications."))
        };
        // check_datestyle: some key words match by prefix ("PostgreSQL", "European").
        let (s, o) = match part.as_str() {
            "iso" => (Some("ISO"), None),
            "sql" => (Some("SQL"), None),
            p if p.starts_with("postgres") => (Some("Postgres"), None),
            "german" => (Some("German"), None),
            "ymd" => (None, Some("YMD")),
            p if p == "dmy" || p.starts_with("euro") => (None, Some("DMY")),
            p if p == "mdy" || p == "us" || p.starts_with("noneuro") => (None, Some("MDY")),
            "default" => (Some("ISO"), Some("MDY")),
            "" => continue,
            _ => {
                return Err(err!(
                    INVALID_PARAMETER_VALUE,
                    "invalid value for parameter \"DateStyle\": \"{raw}\""
                )
                .detail(format!("Unrecognized key word: \"{part}\".")));
            }
        };
        if let Some(s) = s {
            if have_style && style != s {
                return Err(conflict("DateStyle"));
            }
            style = s.into();
            have_style = true;
            // German implies DMY unless an order is given.
            if s == "German" && !have_order {
                order = "DMY".into();
            }
        }
        if let Some(o) = o {
            if have_order && order != o {
                return Err(conflict("DateStyle"));
            }
            order = o.into();
            have_order = true;
        }
    }
    Ok(format!("{style}, {order}"))
}

/// Validate and normalise a value for a known parameter.
/// `plpgsql_extra_checks_check_hook`: `all`, `none`, or a list of the checks.
fn plpgsql_extra_checks(name: &str, raw: &str) -> Result<()> {
    if raw.eq_ignore_ascii_case("all") || raw.eq_ignore_ascii_case("none") {
        return Ok(());
    }
    let invalid = |detail: String| {
        Error::new(
            code::INVALID_PARAMETER_VALUE,
            format!("invalid value for parameter \"{name}\": \"{raw}\""),
        )
        .detail(detail)
    };
    let Some(list) = split_identifiers(raw) else {
        return Err(invalid("List syntax is invalid.".into()));
    };
    for tok in list {
        let t = tok.to_ascii_lowercase();
        match t.as_str() {
            "shadowed_variables" | "too_many_rows" | "strict_multi_assignment" => {}
            "all" | "none" => {
                return Err(invalid(format!(
                    "Key word \"{tok}\" cannot be combined with other key words."
                )));
            }
            _ => return Err(invalid(format!("Unrecognized key word: \"{tok}\"."))),
        }
    }
    Ok(())
}

/// `check_restrict_nonsystem_relation_kind`: which kinds of non-system relations a value
/// restricts, (views, foreign tables); the DETAIL of an invalid one.
pub fn restrict_kinds(raw: &str) -> std::result::Result<(bool, bool), String> {
    if raw.trim().is_empty() {
        return Ok((false, false));
    }
    let Some(list) = split_identifiers(raw) else {
        return Err("List syntax is invalid.".into());
    };
    let mut kinds = (false, false);
    for tok in list {
        if tok.eq_ignore_ascii_case("view") {
            kinds.0 = true;
        } else if tok.eq_ignore_ascii_case("foreign-table") {
            kinds.1 = true;
        } else {
            return Err(format!("Unrecognized key word: \"{tok}\"."));
        }
    }
    Ok(kinds)
}

/// The kinds of non-system relations `restrict_nonsystem_relation_kind` keeps queries from
/// reading: (views, foreign tables).
pub fn restricted_kinds(st: &Settings) -> (bool, bool) {
    st.get_str("restrict_nonsystem_relation_kind")
        .and_then(|v| restrict_kinds(v).ok())
        .unwrap_or_default()
}

/// `SplitIdentifierString` on commas: the identifiers (downcased unless quoted), or `None`
/// when the list is malformed.
pub(crate) fn split_identifiers(raw: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut it = raw.chars().peekable();
    loop {
        while it.peek().is_some_and(|c| c.is_whitespace()) {
            it.next();
        }
        let mut cur = String::new();
        if it.peek() == Some(&'"') {
            it.next();
            loop {
                match it.next()? {
                    '"' if it.peek() == Some(&'"') => {
                        it.next();
                        cur.push('"');
                    }
                    '"' => break,
                    c => cur.push(c),
                }
            }
        } else {
            while let Some(&c) = it.peek() {
                if c == ',' || c.is_whitespace() {
                    break;
                }
                cur.extend(c.to_lowercase());
                it.next();
            }
            if cur.is_empty() {
                return None;
            }
        }
        while it.peek().is_some_and(|c| c.is_whitespace()) {
            it.next();
        }
        out.push(cur);
        match it.next() {
            None => return Some(out),
            Some(',') => {}
            Some(_) => return None,
        }
    }
}


fn invalid_value(name: &str, raw: &str) -> Error {
    err!(
        INVALID_PARAMETER_VALUE,
        "invalid value for parameter \"{name}\": \"{raw}\""
    )
}

/// The unit as range errors print it: (" ", "ms") or ("", "").
fn unit_words(unit: Unit) -> (&'static str, &'static str) {
    match unit.name() {
        Some(u) => (" ", u),
        None => ("", ""),
    }
}

/// Validate and normalise a value for a known parameter (`parse_and_validate_value` and the
/// check hooks the engine has).
fn normalize(def: &Def, raw: &str) -> Result<String> {
    let name = def.name;
    Ok(match def.kind {
        Kind::Str => match name {
            "TimeZone" | "log_timezone" => {
                // check_timezone (its errors carry DETAILs for SET TimeZone).
                crate::types::datetime::check_timezone(raw, IntervalStyle::Postgres)
                    .map_err(|e| {
                        if name == "TimeZone" {
                            e
                        } else {
                            invalid_value(name, raw)
                        }
                    })?
                    .name()
            }
            "DateStyle" => normalize_datestyle(raw, def.default)?,
            // check_client_encoding: any encoding (by any of its names) shown by its canonical
            // name; the session converts to and from it (server.rs). Whether it converts to
            // the database's: `Settings::client_encoding`.
            "client_encoding" => {
                use crate::types::encnames;
                let Some(id) = encnames::encoding_id(raw.trim()) else {
                    return Err(invalid_value(name, raw));
                };
                encnames::encoding_name(id as i64)
                    .ok_or_else(|| invalid_value(name, raw))?
                    .to_string()
            }
            "plpgsql.extra_errors" | "plpgsql.extra_warnings" => {
                plpgsql_extra_checks(name, raw)?;
                raw.to_string()
            }
            "log_connections" => {
                crate::log::ConnAspects::parse(raw).map_err(|d| invalid_value(name, raw).detail(d))?;
                raw.to_string()
            }
            "restrict_nonsystem_relation_kind" => {
                restrict_kinds(raw).map_err(|d| invalid_value(name, raw).detail(d))?;
                raw.to_string()
            }
            _ => raw.to_string(),
        },
        Kind::Bool => {
            let b = parse_bool_setting(name, raw)?;
            if name == "default_with_oids" && b {
                bail!(
                    FEATURE_NOT_SUPPORTED,
                    "tables declared WITH OIDS are not supported"
                );
            }
            if b { "on" } else { "off" }.into()
        }
        Kind::Int(unit) => {
            let n = parse_int(raw, unit).map_err(|hint| {
                let e = invalid_value(name, raw);
                match hint {
                    Some(h) => e.hint(h),
                    None => e,
                }
            })?;
            if (n as f64) < def.min || (n as f64) > def.max {
                let (sp, u) = unit_words(unit);
                bail!(
                    INVALID_PARAMETER_VALUE,
                    "{n}{sp}{u} is outside the valid range for parameter \"{name}\" ({}{sp}{u} .. {}{sp}{u})",
                    def.min as i64,
                    def.max as i64
                );
            }
            if name == "max_stack_depth" && n > crate::stack::MAX_STACK_DEPTH_KB {
                // check_max_stack_depth: the platform's limit (Postgres's 8MB `ulimit -s`, less
                // its 512kB slop; the engine's own stack grows as needed, its budget follows
                // the setting).
                return Err(Error::new(
                    code::INVALID_PARAMETER_VALUE,
                    format!("invalid value for parameter \"{name}\": {n}"),
                )
                .detail(format!(
                    "\"max_stack_depth\" must not exceed {}kB.",
                    crate::stack::MAX_STACK_DEPTH_KB
                ))
                .hint("Increase the platform's stack depth limit via \"ulimit -s\" or local equivalent."));
            }
            n.to_string()
        }
        Kind::Real(unit) => {
            let f = parse_real(raw, unit).map_err(|hint| {
                let e = invalid_value(name, raw);
                match hint {
                    Some(h) => e.hint(h),
                    None => e,
                }
            })?;
            if f < def.min || f > def.max {
                let (sp, u) = unit_words(unit);
                bail!(
                    INVALID_PARAMETER_VALUE,
                    "{}{sp}{u} is outside the valid range for parameter \"{name}\" ({}{sp}{u} .. {}{sp}{u})",
                    format_g(f),
                    format_g(def.min),
                    format_g(def.max)
                );
            }
            f.to_string()
        }
        Kind::Enum(options) => {
            let l = raw.trim().to_ascii_lowercase();
            if let Some(o) = options.iter().find(|o| o.eq_ignore_ascii_case(&l)) {
                return Ok(o.to_string());
            }
            // Hidden spellings: booleans for on/off style enums, "debug" for debug2.
            if options.contains(&"on")
                && options.contains(&"off")
                && let Some(b) = parse_bool(&l).filter(|_| {
                    matches!(l.as_str(), "true" | "false" | "yes" | "no" | "1" | "0")
                })
            {
                return Ok(if b { "on" } else { "off" }.into());
            }
            if l == "debug" && options.contains(&"debug2") {
                return Ok("debug2".into());
            }
            return Err(invalid_value(name, raw)
                .hint(format!("Available values: {}.", options.join(", "))));
        }
    })
}

/// Whether the context of `d` lets it change now (`set_config_with_handle`'s context
/// checks). `startup`: from the connection's startup packet.
/// Whether SET takes `d` now; `may`: also one only superusers may set.
fn check_context(d: &Def, may: bool, startup: bool) -> Result<()> {
    let cant = |msg: String| Error::new(code::CANT_CHANGE_RUNTIME_PARAM, msg);
    match d.context {
        Context::Internal => Err(cant(format!(
            "parameter \"{}\" cannot be changed",
            d.name
        ))),
        Context::Postmaster => Err(cant(format!(
            "parameter \"{}\" cannot be changed without restarting the server",
            d.name
        ))),
        Context::Sighup => Err(cant(format!(
            "parameter \"{}\" cannot be changed now",
            d.name
        ))),
        Context::SuBackend if startup && !may => Err(Error::new(
            code::INSUFFICIENT_PRIVILEGE,
            format!("permission denied to set parameter \"{}\"", d.name),
        )),
        Context::SuBackend | Context::Backend if !startup => Err(cant(format!(
            "parameter \"{}\" cannot be set after connection start",
            d.name
        ))),
        Context::Superuser if !may => Err(Error::new(
            code::INSUFFICIENT_PRIVILEGE,
            format!("permission denied to set parameter \"{}\"", d.name),
        )),
        _ => Ok(()),
    }
}

/// A value `SET name = value` would accept, normalised (ALTER ROLE / DATABASE … SET); `may`: see
/// `Settings::set_granted`.
pub fn check_setting(name: &str, value: &str, may: bool) -> Result<String> {
    match find(name) {
        Some(d) => {
            check_context(d, may, false)?;
            if d.name == "DateStyle" {
                return normalize_datestyle(value, d.default);
            }
            normalize(d, value)
        }
        None if name.contains('.') => {
            check_custom_name(name, &[])?;
            Ok(value.to_string())
        }
        None => bail!(
            UNDEFINED_OBJECT,
            "unrecognized configuration parameter \"{name}\""
        ),
    }
}

/// Migration error for the retired standalone server selector.
pub const REMOVED_ENGINE_MODE: &str = "roll.engine_mode has been removed; remove this setting; the server now uses the former performance defaults (override caches and idle close with CLI flags)";

/// A custom (placeholder) parameter's name must be valid and outside reserved prefixes.
fn check_custom_name(name: &str, reserved: &[&str]) -> Result<()> {
    if name.eq_ignore_ascii_case("roll.engine_mode") {
        bail!(INVALID_PARAMETER_VALUE, "{REMOVED_ENGINE_MODE}");
    }
    if !valid_custom_name(name) {
        return Err(Error::new(
            code::INVALID_NAME,
            format!("invalid configuration parameter name \"{name}\""),
        )
        .detail("Custom parameter names must be two or more simple identifiers separated by dots."));
    }
    let prefix = name.split('.').next().unwrap_or("");
    if reserved.iter().any(|r| r.eq_ignore_ascii_case(prefix)) {
        return Err(Error::new(
            code::INVALID_NAME,
            format!("invalid configuration parameter name \"{name}\""),
        )
        .detail(format!("\"{prefix}\" is a reserved prefix.")));
    }
    Ok(())
}

/// pg_settings_get_flags(name): the parameter's flags, or None when there is no such one.
pub fn flags(name: &str) -> Option<&'static [&'static str]> {
    find(name).map(|d| d.flags)
}

/// The GUC_SUPERUSER_ONLY parameters (guc_tables.c; pg_settings_get_flags doesn't show the
/// flag): SHOW and current_setting need pg_read_all_settings' privileges, and pg_settings
/// and SHOW ALL leave them out without.
const SUPERUSER_ONLY: &[&str] = &[
    "config_file",
    "data_directory",
    "dynamic_library_path",
    "extension_control_path",
    "external_pid_file",
    "hba_file",
    "ident_file",
    "jit_provider",
    "krb_server_keyfile",
    "log_directory",
    "log_filename",
    "oauth_validator_libraries",
    "primary_conninfo",
    "session_preload_libraries",
    "shared_preload_libraries",
    "ssl_ciphers",
    "ssl_dh_params_file",
    "ssl_groups",
    "ssl_max_protocol_version",
    "ssl_min_protocol_version",
    "ssl_passphrase_command",
    "ssl_tls13_ciphers",
    "unix_socket_directories",
];

/// A GUC_IS_NAME value as it is kept: truncated, with its NOTICE (`take_name_notices`).
pub(crate) fn as_name(v: &str) -> String {
    if let Some(e) = crate::sql::scs::truncation_notice(v) {
        note_later(e);
    }
    crate::catalog::truncate_ident(v).to_string()
}

/// A notice of a setting made where none can be sent, until the session sends it (`take_name_notices`).
pub(crate) fn note_later(e: Error) {
    NAME_NOTICES.with(|n| n.borrow_mut().push(e));
}

fn denied(name: &str) -> Error {
    Error::new(code::INSUFFICIENT_PRIVILEGE, format!("permission denied to set parameter \"{name}\""))
}

fn unrecognized(name: &str) -> Error {
    err!(UNDEFINED_OBJECT, "unrecognized configuration parameter \"{name}\"").routine_at("find_option", 1276)
}

/// How `Settings::act_as` changes who the session is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ActAs {
    Set { local: bool, in_txn: bool },
    /// A function's SET clause, for its duration.
    Saved,
    /// ALTER ROLE / DATABASE ... SET at login: what RESET goes back to.
    Default,
    /// The startup packet's, likewise.
    Client,
}

/// The canonical name of `name` when it is a GUC_SUPERUSER_ONLY parameter.
pub fn superuser_only(name: &str) -> Option<&'static str> {
    find(name).map(|d| d.name).filter(|n| SUPERUSER_ONLY.contains(n))
}

/// The parameters ALTER SYSTEM refuses besides internal ones (GUC_DISALLOW_IN_FILE /
/// GUC_DISALLOW_IN_AUTO_FILE).
const DISALLOW_IN_AUTO_FILE: &[&str] = &[
    "allow_alter_system",
    "config_file",
    "data_directory",
    "role",
    "seed",
    "session_authorization",
    "transaction_deferrable",
    "transaction_isolation",
    "transaction_read_only",
];

/// What a configuration file's `name = raw` is (ProcessConfigFile's lookups).
pub enum FileParam {
    /// A built-in parameter or an extension library's: its canonical name, context (as
    /// pg_settings names it), and the value normalized (None: invalid).
    Known {
        canon: &'static str,
        context: &'static str,
        module: bool,
        value: Option<String>,
        default: &'static str,
    },
    /// A custom name (a placeholder's), in lower case.
    Custom(String),
    /// Neither: "unrecognized configuration parameter".
    Unknown,
}

pub fn file_param(name: &str, raw: &str) -> FileParam {
    match find_any(name) {
        Some(d) => FileParam::Known {
            canon: d.name,
            context: d.context.name(),
            module: d.module.is_some(),
            value: normalize(d, raw).ok(),
            default: d.default,
        },
        None if check_custom_name(name, &[]).is_ok() => FileParam::Custom(name.to_ascii_lowercase()),
        None => FileParam::Unknown,
    }
}

/// One row of pg_settings.
pub struct SettingRow {
    pub name: String,
    /// The value in its base unit (pg_settings.setting).
    pub setting: String,
    /// SHOW's form of the value.
    pub shown: String,
    pub unit: Option<&'static str>,
    pub category: &'static str,
    pub short_desc: &'static str,
    pub extra_desc: Option<&'static str>,
    pub context: &'static str,
    pub vartype: &'static str,
    pub source: String,
    pub min_val: Option<&'static str>,
    pub max_val: Option<&'static str>,
    pub enumvals: Option<&'static [&'static str]>,
    pub boot_val: String,
    pub reset_val: String,
    /// Where the configuration files set the value in effect (source "configuration file").
    pub sourcefile: Option<(&'static str, u32)>,
    pub pending_restart: bool,
}

impl Settings {
    pub fn new() -> Settings {
        Settings::default()
    }

    /// The value of parameter `name` changed (or may have): drop what was derived from the
    /// settings unless it can't depend on it.
    fn touched(&mut self, name: &str) {
        if !NOT_DERIVED.contains(&name) {
            self.derived = DerivedCache::default();
        }
    }

    /// Changes whenever a value that anything derived reads changes (see `touched`): equal
    /// generations mean equal settings.
    pub fn generation(&self) -> u64 {
        self.derived().generation
    }

    /// The values every setting has now (but those `touched` leaves out), which caches
    /// shared by sessions are keyed by: equal keys mean equal settings, as equal generations
    /// do within a session.
    pub fn values_key(&self) -> Arc<ValuesKey> {
        self.derived().values_key.clone()
    }

    /// The planner's settings as `read` gives them from these settings, read once per
    /// generation.
    pub(crate) fn planner(
        &self,
        read: impl FnOnce(&Settings) -> (crate::sql::paths::Gucs, crate::sql::paths::parallel::ParCfg),
    ) -> &(crate::sql::paths::Gucs, crate::sql::paths::parallel::ParCfg) {
        self.derived().planner.get_or_init(|| read(self))
    }

    /// The joins' settings as `read` gives them from these settings, read once per
    /// generation.
    pub(crate) fn join_gucs(
        &self,
        read: impl FnOnce(&Settings) -> crate::sql::joins::JoinGucs,
    ) -> crate::sql::joins::JoinGucs {
        *self.derived().joins.get_or_init(|| read(self))
    }

    /// What a function's call reads.
    pub(crate) fn calls(&self) -> Calls {
        *self.derived().calls.get_or_init(|| {
            let track = self.get_str("track_functions");
            Calls {
                track_pl: matches!(track, Some("all" | "pl")),
                track_all: track == Some("all"),
                extra: ExtraChecks::read(self),
                asserts: !matches!(self.get_str("plpgsql.check_asserts"), Some("off" | "false")),
            }
        })
    }

    fn derived(&self) -> &Derived {
        self.derived.0.get_or_init(|| {
            static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut fmt = self.build_format_ctx();
            fmt.settings = generation;
            let mut values: Vec<(String, String)> = self
                .values
                .iter()
                .chain(self.defaults.iter().filter(|(k, _)| !self.values.contains_key(*k)))
                .filter(|(k, _)| !NOT_DERIVED.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            values.sort();
            Box::new(Derived {
                generation,
                values_key: Arc::new(ValuesKey(values)),
                fmt,
                lex: crate::sql::scs::LexOpts {
                    encoding: self
                        .get_str("server_encoding")
                        .and_then(crate::types::encnames::encoding_id)
                        .unwrap_or(crate::types::mbconv::UTF8),
                    ..crate::sql::scs::LexOpts::from_settings(
                        self.bool("standard_conforming_strings"),
                        self.bool("escape_string_warning"),
                        self.get_str("backslash_quote").unwrap_or_default(),
                        self.get_str("client_encoding").unwrap_or_default(),
                    )
                },
                statement_timeout: self.int("statement_timeout"),
                max_stack_depth: self.int("max_stack_depth"),
                search_path: search_path_items(self.get_str("search_path").unwrap_or_default()),
                role: self.kept(Identity::Role).and_then(|k| k.role).map(|r| r.0),
                session: self.kept(Identity::SessionAuthorization).and_then(|k| k.role).map(|r| r.0),
                path_memo: PathMemo::default(),
                planner: std::sync::OnceLock::new(),
                joins: std::sync::OnceLock::new(),
                calls: std::sync::OnceLock::new(),
                default_txn: (
                    self.get_str("default_transaction_isolation")
                        .and_then(crate::txn::Isolation::parse)
                        .unwrap_or(crate::txn::Isolation::ReadCommitted),
                    self.bool("default_transaction_read_only"),
                ),
                lock_timeout: self.int("lock_timeout"),
                track_counts: self.get_str("track_counts").is_none_or(|v| v != "off"),
                stats_fetch: match self.get_str("stats_fetch_consistency") {
                    Some("none") => 0,
                    Some("snapshot") => 2,
                    _ => 1,
                },
                replica_role: self.get_str("session_replication_role") == Some("replica"),
                logs_statements: self.get_str("log_statement").is_some_and(|v| v != "none")
                    || self.bool("log_duration")
                    || self.int("log_min_duration_statement") >= 0
                    || self.int("log_min_duration_sample") >= 0,
                logs_inside: self.bool("log_lock_waits")
                    || self.get_str("auto_explain.log_nested_statements") == Some("on"),
                workers_alone: !self.bool("parallel_leader_participation"),
                forced_parallel: self
                    .get_str("debug_parallel_query")
                    .is_some_and(|v| matches!(v, "on" | "true" | "yes" | "1"))
                    && self.get_str("max_parallel_workers").and_then(|v| v.parse::<i64>().ok()).unwrap_or(8) > 0,
                hot: Hot {
                    idle_session_timeout: self.int("idle_session_timeout"),
                    idle_in_transaction_timeout: self.int("idle_in_transaction_session_timeout"),
                    transaction_timeout: self.int("transaction_timeout"),
                    deadlock_timeout: self.int("deadlock_timeout"),
                    activity_query_size: self
                        .get_str("track_activity_query_size")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(1024),
                    row_security: self.get_str("row_security") != Some("off"),
                    force_custom: match self.get_str("plan_cache_mode") {
                        Some("force_generic_plan") => Some(false),
                        Some("force_custom_plan") => Some(true),
                        _ => None,
                    },
                    async_commit: self
                        .get_str("synchronous_commit")
                        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "off" | "false" | "no" | "0"))
                        .then(|| self.int("wal_writer_delay").max(1) as u64),
                    commit_delay: self.int("commit_delay") as u32,
                    commit_siblings: self.int("commit_siblings") as u32,
                    default_deferrable: self.bool("default_transaction_deferrable"),
                    application_name: self.show("application_name").unwrap_or_default(),
                    parallel_workers: {
                        let num = |n: &str, d: usize| self.get_str(n).and_then(|v| v.parse::<usize>().ok()).unwrap_or(d);
                        (num("max_parallel_workers", 8), num("max_parallel_workers_per_gather", 2))
                    },
                    min_parallel_pages: {
                        let num = |n: &str, d: f64| self.get_str(n).and_then(|v| v.parse::<f64>().ok()).unwrap_or(d);
                        (num("min_parallel_table_scan_size", 1024.0), num("min_parallel_index_scan_size", 64.0))
                    },
                },
            })
        })
    }

    /// stats_fetch_consistency: 0 none, 1 cache, 2 snapshot.
    pub fn stats_fetch_consistency(&self) -> u8 {
        self.derived().stats_fetch
    }

    /// Changes of stats_fetch_consistency defer snapshot clearing until a cumulative read.
    pub fn stats_fetch_generation(&self) -> u64 {
        self.stats_fetch.1
    }

    /// What `name` was given a value for (its assign hook, after it has the value). `running`: see
    /// `Limits::set_transaction_timeout`.
    fn assigned(&mut self, name: &str, running: bool) {
        match name {
            "lock_timeout" => self.limits.0.set_lock_timeout(self.int(name)),
            "deadlock_timeout" => self.limits.0.set_deadlock_timeout(self.int(name)),
            "transaction_timeout" => self.limits.0.set_transaction_timeout(self.int(name), running),
            "stats_fetch_consistency" => self.stats_fetch_assigned(),
            _ => {}
        }
    }

    /// The open transaction's limits, or its block's before it has one.
    pub fn limits(&self) -> Arc<Limits> {
        self.limits.0.clone()
    }

    /// A transaction or a block starts: its limits, which these settings keep from now on. (The last transaction's object unless
    /// that is still there: a prepared one, or one ending as a procedure's next begins.)
    pub fn start_limits(&mut self) -> Arc<Limits> {
        let hot = self.hot();
        let new = Limits::new(self.lock_timeout(), hot.deadlock_timeout, hot.transaction_timeout);
        new.start();
        match Arc::get_mut(&mut self.limits.0) {
            Some(l) => *l = new,
            None => self.limits.0 = Arc::new(new),
        }
        self.limits.0.clone()
    }

    fn stats_fetch_assigned(&mut self) {
        let mode = match self.get_str("stats_fetch_consistency") {
            Some("none") => 0,
            Some("snapshot") => 2,
            _ => 1,
        };
        if self.stats_fetch.0 != mode {
            self.stats_fetch = (mode, self.stats_fetch.1 + 1);
        }
    }

    /// Whether `track_counts` is on.
    pub fn track_counts(&self) -> bool {
        self.derived().track_counts
    }

    /// Whether statements get log_statement / duration lines (`Derived::logs_statements`).
    pub fn logs_statements(&self) -> bool {
        self.derived().logs_statements
    }

    /// Whether a statement writes log lines from inside it (`Derived::logs_inside`).
    pub fn logs_inside(&self) -> bool {
        self.derived().logs_inside
    }

    /// Whether parallel workers alone run a Gather's part (`Derived::workers_alone`).
    pub fn workers_alone(&self) -> bool {
        self.derived().workers_alone
    }

    /// debug_parallel_query on (as a boolean's spellings) and max_parallel_workers above 0:
    /// a streamed query may run as a parallel worker would (`session::in_parallel_worker`).
    pub fn forced_parallel(&self) -> bool {
        self.derived().forced_parallel
    }

    /// Whether `session_replication_role` is `replica`.
    pub fn replica_role(&self) -> bool {
        self.derived().replica_role
    }

    /// A login-time default (ALTER ROLE / DATABASE ... SET): validated like SET; RESET returns to it.
    /// `may`: see `set_granted`.
    pub fn set_default(&mut self, name: &str, value: &str, may: bool) -> Result<()> {
        self.set_full(name, Some(value), false, false, may, true)?;
        let canon = canonical_name(name);
        if let Some(v) = self.values.remove(&canon) {
            self.defaults.insert(canon.clone(), v);
            if self.doubtful.remove(&canon) {
                self.doubtful_defaults.insert(canon.clone());
            } else {
                self.doubtful_defaults.remove(&canon);
            }
        }
        self.touched(&canon);
        self.stats_fetch_assigned();
        Ok(())
    }

    /// A startup-packet setting (PGC_S_CLIENT): what RESET returns to, source "client".
    pub fn set_client_default(&mut self, name: &str, value: &str, may: bool) -> Result<()> {
        self.set_default(name, value, may)?;
        self.note_client(name);
        Ok(())
    }

    fn note_client(&mut self, name: &str) {
        let canon = canonical_name(name);
        if !self.client.contains(&canon) {
            self.client.push(canon);
        }
    }

    /// The session's login (InitializeSessionUserId).
    pub fn log_in(&mut self, user: &str, oid: u32, superuser: bool) {
        self.touched("session_authorization");
        self.defaults.insert("session_authorization".into(), Kept { name: user, role: Some((oid, superuser)) }.text());
        self.values.insert("is_superuser".into(), if superuser { "on" } else { "off" }.into());
        self.stats_fetch_assigned();
    }

    /// The session acts as `allowed` says: the only way `role`, `session_authorization` and
    /// `is_superuser` change (`identity`).
    pub fn act_as(&mut self, allowed: super::identity::Allowed, how: ActAs) {
        let (identity, value, superuser) = allowed.into_parts();
        // (InitializeSessionUserId sets it with priority over both, PGC_S_OVERRIDE: they are checked only.)
        if identity == Identity::SessionAuthorization && matches!(how, ActAs::Default | ActAs::Client) {
            return;
        }
        let value = value.map(|(name, oid)| Kept { name: &name, role: oid.map(|o| (o, superuser)) }.text());
        let mut set = vec![(identity.name(), value.clone())];
        // (set_config_with_handle: SET SESSION AUTHORIZATION sets role to none, its RESET resets it.)
        if identity == Identity::SessionAuthorization {
            set.push(("role", value.map(|_| "none".to_string())));
        }
        let su = if superuser { "on" } else { "off" };
        if self.get_raw("is_superuser").as_deref() != Some(su) {
            set.push(("is_superuser", Some(su.to_string())));
        }
        let state = match how {
            ActAs::Set { local: true, in_txn: true } => Some(StackState::Local),
            ActAs::Set { in_txn: true, .. } => Some(StackState::Set),
            ActAs::Saved => Some(StackState::Save),
            _ => None,
        };
        for (name, value) in set {
            if let Some(state) = state {
                self.push_old(name, state);
            }
            self.touched(name);
            let default = matches!(how, ActAs::Default | ActAs::Client) && name == "role";
            match value {
                Some(v) if default => {
                    self.values.remove(name);
                    self.defaults.insert(name.to_string(), v);
                }
                Some(v) => {
                    self.values.insert(name.to_string(), v);
                }
                None => {
                    self.values.remove(name);
                }
            }
            if how == ActAs::Client && default {
                self.note_client(name);
            }
            // (is_superuser is marked before session_authorization, whose assignment marks it last: the
            // client hears session_authorization first.)
            if REPORTED.contains(&name) {
                let at = self.changed.iter().rposition(|n| n == "session_authorization");
                match at.filter(|_| name == "is_superuser" && identity == Identity::SessionAuthorization) {
                    Some(i) => self.changed.insert(i, name.to_string()),
                    None => self.changed.push(name.to_string()),
                }
            }
        }
        self.stats_fetch_assigned();
    }

    /// The role `role` or `session_authorization` names (None: none, or the login's).
    pub fn acting_as(&self, identity: Identity) -> Option<u32> {
        let d = self.derived();
        match identity {
            Identity::Role => d.role,
            Identity::SessionAuthorization => d.session,
        }
    }

    /// The role RESET makes it.
    pub fn reset_identity(&self, identity: Identity) -> Option<u32> {
        Kept::read(self.defaults.get(identity.name())?).role.map(|r| r.0)
    }

    fn kept(&self, identity: Identity) -> Option<Kept<'_>> {
        let name = identity.name();
        self.values.get(name).or_else(|| self.defaults.get(name)).map(|v| Kept::read(v))
    }

    /// is_superuser is what it is for the role that the end of a transaction or a function went back to. (Its
    /// own entries miss a change that left it as it was: SET LOCAL ROLE to a superuser, then SET ROLE to
    /// another.)
    fn follow_identity(&mut self) {
        let of = |i| self.kept(i).and_then(|k| k.role);
        let Some((_, superuser)) = of(Identity::Role).or_else(|| of(Identity::SessionAuthorization)) else {
            return;
        };
        let su = if superuser { "on" } else { "off" };
        if self.get_str("is_superuser") != Some(su) {
            self.touched("is_superuser");
            self.values.insert("is_superuser".into(), su.into());
            self.changed.push("is_superuser".into());
        }
    }

    /// `check_setting` of a value to store (ALTER ROLE / DATABASE ... SET), with the parameters of the
    /// libraries this session has (validate_option_array_item).
    pub fn check_stored(&self, name: &str, value: &str, may: bool) -> Result<String> {
        match self.def(name) {
            Some(d) if d.module.is_some() => {
                check_context(d, may, false)?;
                normalize(d, value)
            }
            _ => {
                let v = check_setting(name, value, may)?;
                self.check_known(name, may)?;
                Ok(v)
            }
        }
    }

    /// After a panic: no security-restricted operation is under way.
    pub fn clear_restricted(&mut self) {
        self.restricted = 0;
    }

    /// Whether a security-restricted operation is under way.
    pub fn is_restricted(&self) -> bool {
        self.restricted > 0
    }

    /// A value of the cluster's configuration file (source "configuration file", as
    /// `gucs.tsv` gives it): what the session starts with and RESET returns to.
    pub fn set_config_file(&mut self, name: &str, value: &str) {
        if let Some(d) = self.def(name).filter(|d| !guarded(d.name)) {
            let canon = d.name;
            // (Stored as SET stores it: `64kB` of a kB parameter is `64`.)
            let value = normalize(d, value).unwrap_or_else(|_| value.to_string());
            self.touched(canon);
            self.config.insert(canon.to_string(), value);
        }
        self.stats_fetch_assigned();
    }

    /// A value of the server's command line (`roll-engine --max-prepared-transactions`,
    /// `--shared-preload-libraries`; PGC_S_ARGV): above the configuration files.
    pub fn set_command_line(&mut self, name: &str, value: &str) {
        // (An extension library's parameter too: it applies once the library is loaded.)
        if guarded(name) {
        } else if let Some(d) = find_any(name) {
            let Ok(v) = normalize(d, value) else { return };
            self.touched(d.name);
            self.config.insert(d.name.to_string(), v);
            if !self.argv.contains(&d.name) {
                self.argv.push(d.name);
            }
        } else if check_custom_name(name, &self.reserved).is_ok() {
            // Custom command-line parameters create placeholders too. Keep their reset
            // value below session and role/database settings, above configuration files.
            let canon = name.to_ascii_lowercase();
            self.touched(&canon);
            self.defaults.insert(canon, value.to_string());
        }
        self.stats_fetch_assigned();
    }

    /// A value the server sets as it starts, keeping the parameter's own source (hba_file's
    /// "override": SelectConfigFiles' PGC_S_OVERRIDE).
    pub fn set_server_start(&mut self, name: &str, value: &str) {
        if let Some(d) = find(name).filter(|d| !guarded(d.name)) {
            self.touched(d.name);
            self.config.insert(d.name.to_string(), value.to_string());
        }
        self.stats_fetch_assigned();
    }

    /// The configuration files' values this session has (`sysconf::Loaded::generation`).
    pub fn file_generation(&self) -> u64 {
        self.file.generation
    }

    /// Take the configuration files' values of a reload (a backend's ProcessConfigFile at
    /// SIGHUP). PGC_BACKEND / PGC_SU_BACKEND parameters keep the values the session started
    /// with; reported parameters whose value changed go out as ParameterStatus.
    pub fn adopt_file_layer(&mut self, new: Arc<crate::sysconf::Loaded>) {
        if Arc::ptr_eq(&self.file, &new) {
            return;
        }
        let before: Vec<String> = REPORTED.iter().map(|n| self.show_value(n)).collect();
        const LIMITS: [&str; 3] = ["lock_timeout", "deadlock_timeout", "transaction_timeout"];
        let limits = LIMITS.map(|n| self.int(n));
        let kept: Vec<&'static Def> = table()
            .defs
            .iter()
            .filter(|d| matches!(d.context, Context::Backend | Context::SuBackend))
            .filter(|d| {
                self.file.values.get(d.name).map(|f| &f.value) != new.values.get(d.name).map(|f| &f.value)
            })
            .collect();
        let new = if kept.is_empty() {
            new
        } else {
            let mut l = (*new).clone();
            for d in kept {
                match self.file.values.get(d.name) {
                    Some(f) => l.values.insert(d.name.to_string(), f.clone()),
                    None => l.values.remove(d.name),
                };
            }
            l.refresh_differing();
            Arc::new(l)
        };
        // (A placeholder the files made stays when they no longer set it, empty.)
        let gone: Vec<String> = self.file.custom_names().filter(|n| new.custom(n).is_none()).cloned().collect();
        self.file = new;
        for n in gone {
            if self.def(&n).is_none() {
                self.add_placeholder(&n);
            }
        }
        self.derived = DerivedCache::default();
        for (n, b) in REPORTED.iter().zip(before) {
            if self.show_value(n) != b {
                self.changed.push(n.to_string());
            }
        }
        for (n, b) in LIMITS.into_iter().zip(limits) {
            if self.int(n) != b {
                self.assigned(n, true);
            }
        }
        self.stats_fetch_assigned();
    }

    /// postmaster parameters found changed in the files (show_all_file_settings).
    pub fn mark_pending_restart(&mut self, names: &[&'static str]) {
        for n in names {
            if !self.pending.contains(n) {
                self.pending.push(n);
            }
        }
    }

    /// AlterSystemSetConfigFile's checks of `name` and `value` (None: RESET): a parameter
    /// files may set, a value it takes, a custom name this session could create.
    pub fn check_alter_system(&self, name: &str, value: Option<&str>) -> Result<()> {
        let lower = name.to_ascii_lowercase();
        match self.def(name) {
            Some(d) => {
                if d.context == Context::Internal || DISALLOW_IN_AUTO_FILE.contains(&d.name) {
                    bail!(CANT_CHANGE_RUNTIME_PARAM, "parameter \"{name}\" cannot be changed");
                }
                if let Some(v) = value {
                    normalize(d, v)?;
                }
            }
            // (An existing placeholder.)
            None if self.file.custom(&lower).is_some()
                || self.values.contains_key(&lower)
                || self.defaults.contains_key(&lower) => {}
            None if value.is_some() || !valid_custom_name(name) => {
                if !name.contains('.') {
                    bail!(UNDEFINED_OBJECT, "unrecognized configuration parameter \"{name}\"");
                }
                check_custom_name(name, &self.reserved)?;
            }
            None => {}
        }
        if value.is_some_and(|v| v.contains('\n')) {
            bail!(
                INVALID_PARAMETER_VALUE,
                "parameter value for ALTER SYSTEM must not contain a newline"
            );
        }
        Ok(())
    }

    /// Validate `name = value` as SET would, without applying it (`may`: see `set_granted`).
    pub fn check(&self, name: &str, value: &str, may: bool) -> Result<()> {
        self.clone().set_granted(name, Some(value), false, false, may)?;
        self.check_known(name, may)
    }

    /// validate_option_array_item: a parameter nobody here knows may turn out to be superusers', so only
    /// who may set those stores it.
    fn check_known(&self, name: &str, may: bool) -> Result<()> {
        if may || self.def(name).is_some() {
            return Ok(());
        }
        if name.contains('.') { Err(denied(name)) } else { Err(unrecognized(name)) }
    }

    /// Whether who `may` (or may not) set superusers' parameters may take a stored setting of `name` away.
    pub fn check_unset(&self, name: &str, may: bool) -> Result<()> {
        match self.def(name) {
            Some(d) if !may && matches!(d.context, Context::Superuser | Context::SuBackend) => Err(denied(d.name)),
            None if !name.contains('.') => Err(unrecognized(name)),
            _ => self.check_known(name, may),
        }
    }

    /// `start_transaction`'s value of `canon`, while it is kept out of `values` (`txn_view`).
    fn txn_value(&self, canon: &str) -> Option<&'static str> {
        let (v, _) = self.txn_view.as_ref()?;
        TXN_START.iter().position(|n| *n == canon).map(|i| v[i])
    }

    /// check_client_encoding: an encoding with conversions to and from the database's
    /// (PrepareClientEncoding); at startup, InitializeClientEncoding's FATAL.
    fn client_encoding(&self, raw: &str, startup: bool) -> Result<String> {
        use crate::types::{encnames, mbconv};
        let v = normalize(self.def("client_encoding").expect("client_encoding"), raw)?;
        let id = encnames::encoding_id(&v).unwrap_or(mbconv::UTF8);
        let server = self.get_str("server_encoding").and_then(encnames::encoding_id).unwrap_or(mbconv::UTF8);
        if mbconv::has_conversion(id, server) && mbconv::has_conversion(server, id) {
            return Ok(v);
        }
        let (c, s) = (mbconv::server::name(id), mbconv::server::name(server));
        if startup {
            return Err(err!(FEATURE_NOT_SUPPORTED, "conversion between {c} and {s} is not supported").fatal());
        }
        let mut e = invalid_value("client_encoding", raw).detail(format!("Conversion between {c} and {s} is not supported."));
        e.code = crate::error::code::FEATURE_NOT_SUPPORTED;
        Err(e)
    }

    /// Set a value the server owns, bypassing checks.
    pub fn set_internal(&mut self, name: &'static str, value: &str) {
        debug_assert!(!guarded(name), "{name} is set by act_as");
        if guarded(name) {
            return;
        }
        let canon = canonical_name(name);
        self.touched(&canon);
        self.values.insert(canon, value.to_string());
        self.stats_fetch_assigned();
    }

    /// A module reserves its prefix (`MarkGUCPrefixReserved`): placeholders under it go, with
    /// a WARNING each.
    pub fn reserve_prefix(&mut self, prefix: &'static str) -> Vec<Error> {
        if self.reserved.contains(&prefix) {
            return Vec::new();
        }
        self.reserved.push(prefix);
        let mut gone: Vec<String> = self
            .values
            .keys()
            .chain(self.defaults.keys())
            .filter(|n| {
                self.def(n).is_none()
                    && n.split('.').next().is_some_and(|p| p.eq_ignore_ascii_case(prefix))
            })
            .cloned()
            .collect();
        gone.sort();
        gone.dedup();
        // The library's own parameters take the placeholders' values (define_custom_variable:
        // an invalid one is a WARNING, and the parameter keeps its default).
        let mut warnings = Vec::new();
        let mut defined: Vec<(String, &'static Def)> = self
            .values
            .keys()
            .chain(self.defaults.keys())
            .filter_map(|n| Some((n.clone(), self.def(n).filter(|d| d.module.is_some_and(|m| m.eq_ignore_ascii_case(prefix)))?)))
            .collect();
        defined.sort_by(|a, b| a.0.cmp(&b.0));
        defined.dedup_by(|a, b| a.0 == b.0);
        for (n, d) in defined {
            let superusers = matches!(d.context, Context::Superuser | Context::SuBackend);
            let refused = superusers && self.doubtful.remove(&n);
            let default_refused = superusers && self.doubtful_defaults.remove(&n);
            if refused {
                self.stack.remove(&n);
            }
            // (The default first, as define_custom_variable takes them.)
            // (One that has none, a placeholder's that was reset, isn't taken.)
            if self.defaults.get(&n).is_some_and(String::is_empty) {
                self.defaults.remove(&n);
            }
            for (map, refused) in [(&mut self.defaults, default_refused), (&mut self.values, refused)] {
                let Some(v) = map.remove(&n) else { continue };
                if refused {
                    warnings.push(denied(d.name).at_severity(crate::error::Severity::Warning));
                    continue;
                }
                match normalize(d, &v) {
                    Ok(v) => {
                        map.insert(d.name.to_string(), v);
                    }
                    Err(mut e) => {
                        e.severity = crate::error::Severity::Warning;
                        warnings.push(e);
                    }
                }
            }
        }
        if !warnings.is_empty() {
            self.derived = DerivedCache::default();
        }
        if !gone.is_empty() {
            self.derived = DerivedCache::default();
        }
        gone.into_iter()
            .map(|n| {
                self.values.remove(&n);
                self.defaults.remove(&n);
                self.stack.remove(&n);
                let mut e = Error::new(
                    code::INVALID_NAME,
                    format!("invalid configuration parameter name \"{n}\", removing it"),
                )
                .detail(format!("\"{prefix}\" is now a reserved prefix."));
                e.severity = crate::error::Severity::Warning;
                e
            })
            .chain(warnings)
            .collect()
    }

    /// The parameter `name` as this session has it: a built-in one, or one of an extension
    /// library it has loaded.
    fn def(&self, name: &str) -> Option<&'static Def> {
        find_any(name).filter(|d| d.module.is_none_or(|m| self.reserved.iter().any(|r| r.eq_ignore_ascii_case(m))))
    }

    /// An extension library is loaded (its `_PG_init`): its parameters are defined and its
    /// prefix reserved. Returns the WARNINGs that raises.
    /// A custom parameter `name` (one with a dot, no definition) exists from now on, empty
    /// until set (find_option's placeholder).
    pub fn add_placeholder(&mut self, name: &str) {
        let canon = canonical_name(name);
        if canon.contains('.') && self.def(&canon).is_none() && !self.values.contains_key(&canon) && !self.defaults.contains_key(&canon) {
            self.bare(canon);
        }
    }

    /// Whether library `prefix` was loaded (its prefix reserved).
    pub fn module_loaded(&self, prefix: &str) -> bool {
        self.reserved.iter().any(|r| r.eq_ignore_ascii_case(prefix))
    }

    pub fn load_module(&mut self, lib: &str) -> Vec<Error> {
        module_prefixes(lib).into_iter().flat_map(|p| self.reserve_prefix(p)).collect()
    }

    /// Current raw (normalised, unit-less) value.
    pub fn get_raw(&self, name: &str) -> Option<String> {
        self.get_str(name).map(str::to_string)
    }

    /// A session's own value of a parameter, or its role's or database's.
    fn own(&self, canon: &str) -> Option<&str> {
        self.values.get(canon).or_else(|| self.defaults.get(canon)).map(String::as_str)
    }

    /// The raw value somebody gave built-in parameter `d`, whoever it was: None where its own default holds.
    fn given_def(&self, d: &Def) -> Option<&str> {
        self.txn_value(d.name)
            .or_else(|| self.own(d.name))
            .or_else(|| self.config.get(d.name).map(String::as_str))
            .or_else(|| self.file.differing(d.name))
    }

    /// `given_def` of the built-in parameter `name`.
    pub fn given(&self, name: &str) -> Option<&str> {
        self.given_def(self.def(name)?)
    }

    /// `get_raw`, borrowed (no allocation for a built-in parameter or a lower-case name).
    pub fn get_str(&self, name: &str) -> Option<&str> {
        let get = |canon: &str| self.own(canon);
        match self.def(name) {
            Some(d) => Some(
                self.given_def(d)
                    .map(|v| if guarded(d.name) { Kept::read(v).name } else { v })
                    .unwrap_or(d.default),
            ),
            None if name.bytes().any(|c| c.is_ascii_uppercase()) => {
                let lower = name.to_ascii_lowercase();
                get(&lower).or_else(|| self.file.custom(&lower))
            }
            None => get(name).or_else(|| self.file.custom(name)),
        }
    }

    /// SHOW's form of a known parameter's raw value.
    fn shown(d: &Def, raw: &str) -> String {
        // (show_data_directory_mode, show_log_file_mode, show_unix_socket_permissions.)
        if matches!(d.name, "data_directory_mode" | "log_file_mode" | "unix_socket_permissions") {
            return format!("{:04o}", raw.parse::<i64>().unwrap_or(0));
        }
        match d.kind {
            Kind::Int(u) => show_int(raw.parse().unwrap_or(0), u),
            Kind::Real(u) => show_real(raw.parse().unwrap_or(0.0), u),
            _ => raw.to_string(),
        }
    }

    /// `SHOW name` / current_setting(name).
    pub fn show(&self, name: &str) -> Result<String> {
        match self.def(name) {
            Some(d) if d.name == "seed" => Ok("unavailable".into()),
            // show_archive_command: only while archiving.
            Some(d) if d.name == "archive_command" && self.get_str("archive_mode") == Some("off") => {
                Ok("(disabled)".into())
            }
            // show_tcp_keepalives_*: a TCP connection's socket values (0 on a Unix socket).
            Some(d) if self.tcp && d.name.starts_with("tcp_keepalives_") && self.get_str(d.name).is_none_or(|v| v == "0") => {
                let i = ["tcp_keepalives_idle", "tcp_keepalives_interval", "tcp_keepalives_count"].iter().position(|n| *n == d.name);
                Ok(i.map_or_else(|| "0".to_string(), |i| os_keepalives()[i].to_string()))
            }
            Some(d) => Ok(Self::shown(d, self.get_str(d.name).unwrap_or_default())),
            None => match self
                .values
                .get(&name.to_ascii_lowercase())
                .or_else(|| self.defaults.get(&name.to_ascii_lowercase()))
                .map(String::as_str)
                .or_else(|| self.file.custom(&name.to_ascii_lowercase()))
            {
                Some(v) => Ok(v.to_string()),
                None => Err(err!(
                    UNDEFINED_OBJECT,
                    "unrecognized configuration parameter \"{name}\""
                )
                .routine_at("find_option", 1276)),
            },
        }
    }

    pub fn exists(&self, name: &str) -> bool {
        self.def(name).is_some()
            || self.values.contains_key(&name.to_ascii_lowercase())
            || self.defaults.contains_key(&name.to_ascii_lowercase())
            || self.file.custom(&name.to_ascii_lowercase()).is_some()
    }

    /// SET name = value, of a parameter anybody may set. `local` reverts at transaction end; `in_txn`
    /// reverts on rollback.
    pub fn set(
        &mut self,
        name: &str,
        value: Option<&str>,
        local: bool,
        in_txn: bool,
    ) -> Result<()> {
        self.set_granted(name, value, local, in_txn, false)
    }

    /// SET, where `granted` says the role in force may set the parameter also if it is superusers' to set
    /// (`SessionState::may_set`).
    pub fn set_granted(
        &mut self,
        name: &str,
        value: Option<&str>,
        local: bool,
        in_txn: bool,
        granted: bool,
    ) -> Result<()> {
        self.set_full(name, value, local, in_txn, granted, false)
    }

    fn set_full(
        &mut self,
        name: &str,
        value: Option<&str>,
        local: bool,
        in_txn: bool,
        granted: bool,
        startup: bool,
    ) -> Result<()> {
        let (canon, new) = self.checked(name, value, granted, startup)?;
        let made = self.def(name).is_none();
        if in_txn {
            self.push_old(
                &canon,
                if local {
                    StackState::Local
                } else {
                    StackState::Set
                },
            );
        }
        if made {
            // (Only when no older value may come back.)
            if value.is_some() && !granted {
                self.doubtful.insert(canon.clone());
            } else if !self.stack.contains_key(&canon) {
                self.doubtful.remove(&canon);
            }
        }
        self.touched(&canon);
        match new {
            Some(v) => {
                self.note_set(&canon);
                self.values.insert(canon.clone(), v);
            }
            None => {
                // RESET / SET TO DEFAULT
                if !made || self.defaults.contains_key(&canon) || self.file.custom(&canon).is_some() {
                    self.values.remove(&canon);
                    self.order.retain(|n| *n != canon);
                } else {
                    self.bare(canon.clone());
                }
            }
        }
        self.assigned(&canon, true);
        if REPORTED.contains(&canon.as_str()) {
            self.changed.push(canon);
        }
        Ok(())
    }

    /// `name` as it is kept, and `value` as it would be set, if it may be: an error like SET's if not.
    fn checked(&self, name: &str, value: Option<&str>, granted: bool, startup: bool) -> Result<(String, Option<String>)> {
        // (`role`, `session_authorization`: `act_as`. is_superuser: nobody's to set.)
        if let Some(i) = Identity::named(name) {
            return Err(internal(format!("parameter \"{}\" set without a check", i.name())));
        }
        let def = self.def(name);
        let canon = match def {
            Some(d) => d.name.to_string(),
            None => name.to_ascii_lowercase(),
        };
        let new = match def {
            Some(d) => {
                check_context(d, granted, startup)?;
                if value.is_none() && d.flag("NO_RESET") {
                    bail!(
                        FEATURE_NOT_SUPPORTED,
                        "parameter \"{}\" cannot be reset",
                        d.name
                    );
                }
                match value {
                    Some(v) if d.name == "DateStyle" => Some(normalize_datestyle(
                        v,
                        self.get_str("DateStyle").unwrap_or(d.default),
                    )?),
                    Some(v) if d.name == "client_encoding" => {
                        Some(self.client_encoding(v, startup)?)
                    }
                    // (GUC_IS_NAME: truncate_identifier, with its NOTICE.)
                    Some(v) if IS_NAME.contains(&d.name) && v.len() > 63 => {
                        if let Some(e) = crate::sql::scs::truncation_notice(v) {
                            NAME_NOTICES.with(|n| n.borrow_mut().push(e));
                        }
                        Some(normalize(d, &crate::catalog::truncate_ident(v))?)
                    }
                    Some(v) => Some(normalize(d, v)?),
                    None => None,
                }
            }
            None => {
                if !name.contains('.') {
                    bail!(
                        UNDEFINED_OBJECT,
                        "unrecognized configuration parameter \"{name}\""
                    );
                }
                check_custom_name(name, &self.reserved)?;
                value.map(str::to_string)
            }
        };
        Ok((canon, new))
    }

    /// A transaction starts as `isolation` (`Isolation::name`) and `read_only`: SET LOCAL
    /// transaction_isolation and transaction_read_only. Unless they have stack entries
    /// already, without making them yet, nor their entries in `values` (each transaction does
    /// this; few need them): `txn_view`.
    pub fn start_transaction(&mut self, isolation: &'static str, read_only: bool) {
        let values = [isolation, if read_only { "on" } else { "off" }];
        if self.txn_start.is_some() || (!self.stack.is_empty() && TXN_START.iter().any(|n| self.stack.contains_key(*n))) {
            for (name, v) in TXN_START.iter().zip(values) {
                let _ = self.set(name, Some(v), true, true);
            }
            return;
        }
        // (What `set` does with these: user-context parameters, values in canonical form,
        // neither reported nor read by `Derived`.)
        self.txn_view = Some((values, self.level));
    }

    /// Make the stack entries `start_transaction` left out (before the stack or `values` is
    /// used): its values go into `values`, the ones they replace into the stack.
    fn stack_txn_start(&mut self) {
        if let Some((values, level)) = self.txn_view.take() {
            let mut priors = [None, None];
            for ((name, v), prior) in TXN_START.iter().zip(values).zip(&mut priors) {
                *prior = self.values.insert(name.to_string(), v.to_string());
            }
            self.txn_start = Some((level, priors));
        }
        let Some((level, priors)) = self.txn_start.take() else {
            return;
        };
        for (name, prior) in TXN_START.iter().zip(priors) {
            self.stack.insert(
                name.to_string(),
                vec![Stacked {
                    level,
                    state: StackState::Local,
                    prior,
                    masked: None,
                    seq: 0,
                }],
            );
        }
    }

    /// `push_old_value`: remember the value before the first change at this nest level.
    fn push_old(&mut self, name: &str, action: StackState) {
        self.stack_txn_start();
        let level = self.level;
        if let Some(top) = self.stack.get_mut(name).and_then(|s| s.last_mut())
            && top.level >= level
        {
            match action {
                // SET overrides any prior action at the same level.
                StackState::Set => {
                    top.state = StackState::Set;
                    top.masked = None;
                }
                // SET followed by SET LOCAL: remember SET's value.
                StackState::Local if top.state == StackState::Set => {
                    top.masked = self.values.get(name).cloned();
                    top.state = StackState::SetLocal;
                }
                _ => {}
            }
            return;
        }
        self.stacked += 1;
        let entry = Stacked {
            level,
            state: action,
            prior: self.values.get(name).cloned(),
            masked: None,
            seq: self.stacked,
        };
        match self.stack.get_mut(name) {
            Some(stack) => stack.push(entry),
            None => {
                self.stack.insert(name.to_string(), vec![entry]);
            }
        }
    }

    /// `AtEOXact_GUC`: the (sub)transactions at `nest_level` and deeper end. `running`: it's a function or an operation in
    /// the transaction that does, not a (sub)transaction (`Limits::set_transaction_timeout`).
    fn at_eoxact(&mut self, commit: bool, nest_level: usize, running: bool) {
        self.stack_txn_start();
        if self.stack.is_empty() {
            return;
        }
        // (The parameter stacked last is restored first, as guc_stack_list has them.)
        let mut stacks: Vec<_> = std::mem::take(&mut self.stack).into_iter().collect();
        stacks.sort_unstable_by_key(|(_, s)| std::cmp::Reverse(s.first().map_or(0, |e| e.seq)));
        let identity = stacks.iter().any(|(n, _)| guarded(n));
        for (name, mut stack) in stacks {
            // The value to go back to: that of the outermost entry ended (popped last).
            let mut restore: Option<Option<String>> = None;
            while let Some(top) = stack.last()
                && top.level >= nest_level
            {
                let n = stack.len();
                let prev_level = (n >= 2).then(|| stack[n - 2].level);
                let (state, level) = (top.state, top.level);
                if !commit || state == StackState::Save {
                    restore = Some(stack.pop().unwrap().prior);
                } else if level == 1 {
                    let top = stack.pop().unwrap();
                    match state {
                        StackState::SetLocal => restore = Some(top.masked),
                        StackState::Set => {}
                        StackState::Local | StackState::Save => restore = Some(top.prior),
                    }
                } else if prev_level.is_none_or(|p| p < level - 1) {
                    // Nothing saved at the parent level: this entry becomes the parent's.
                    stack.last_mut().unwrap().level -= 1;
                } else {
                    // Merge into the parent level's entry.
                    let top = stack.pop().unwrap();
                    let prev = stack.last_mut().unwrap();
                    match top.state {
                        StackState::Save => {}
                        StackState::Set => {
                            prev.state = StackState::Set;
                            prev.masked = None;
                        }
                        StackState::Local => {
                            if prev.state == StackState::Set {
                                prev.masked = top.prior;
                                prev.state = StackState::SetLocal;
                            }
                        }
                        StackState::SetLocal => {
                            prev.masked = top.masked;
                            prev.state = StackState::SetLocal;
                        }
                    }
                }
            }
            if !stack.is_empty() {
                self.stack.insert(name.clone(), stack);
            }
            let Some(v) = restore else {
                continue;
            };
            self.touched(&name);
            let reported = REPORTED.contains(&name.as_str());
            let before = if reported {
                self.values.get(&name).cloned()
            } else {
                None
            };
            match v {
                Some(v) => match self.values.get_mut(&name) {
                    Some(slot) => *slot = v,
                    None => {
                        self.note_set(&name);
                        self.values.insert(name.clone(), v);
                    }
                },
                // A placeholder (custom) parameter stays once made, at its empty reset
                // value.
                None if self.def(&name).is_none() && !self.defaults.contains_key(&name) => self.bare(name.clone()),
                None => {
                    self.values.remove(&name);
                    self.order.retain(|n| *n != name);
                }
            }
            self.assigned(&name, running);
            if reported && before.as_ref() != self.values.get(&name) {
                self.note_changed(name);
            }
        }
        if identity {
            self.follow_identity();
        }
    }

    /// `name`'s value changed. (The report takes each name at its first change: a function called for every row of a statement
    /// notes its own once.)
    fn note_changed(&mut self, name: String) {
        // (session_authorization each time: what follows it goes before its last, `act_as`.)
        if name == "session_authorization" || !self.changed.contains(&name) {
            self.changed.push(name);
        }
    }

    /// `NewGUCNestLevel`: a function with SET clauses starts; returns its level.
    pub fn push_nest(&mut self) -> usize {
        self.level += 1;
        self.level
    }

    /// A function's SET clause (GUC_ACTION_SAVE at the level `push_nest` gave).
    /// `may`: see `set_granted`.
    pub fn set_saved(&mut self, name: &str, value: &str, may: bool) -> Result<()> {
        let (canon, v) = self.checked(name, Some(value), may, false)?;
        if self.def(name).is_none() {
            match may {
                true => self.doubtful.remove(&canon),
                false => self.doubtful.insert(canon.clone()),
            };
        }
        self.push_old(&canon, StackState::Save);
        self.touched(&canon);
        match v {
            Some(v) => {
                self.values.insert(canon.clone(), v);
            }
            None => {
                self.values.remove(&canon);
            }
        }
        self.assigned(&canon, true);
        if REPORTED.contains(&canon.as_str()) {
            self.note_changed(canon);
        }
        Ok(())
    }

    /// RestrictSearchPath: a security-restricted operation (index build, CLUSTER, REFRESH, …)
    /// sees `search_path` as `pg_catalog, pg_temp`, at a nest level of its own that
    /// `pop_restricted` ends.
    pub fn restrict_search_path(&mut self) -> usize {
        self.restrict_search_path_to("pg_catalog, pg_temp")
    }

    /// `restrict_search_path` to another path: an owner's own, for what the engine does of its own accord (`maintain::AsOwner`).
    pub fn restrict_search_path_to(&mut self, path: &str) -> usize {
        self.restricted += 1;
        let level = self.push_nest();
        self.push_old("search_path", StackState::Save);
        self.touched("search_path");
        self.values
            .insert("search_path".into(), path.into());
        level
    }

    /// The security-restricted operation that `restrict_search_path` began at `level`
    /// ends: every change made at that level goes, what a function it ran SET included
    /// (`AtEOXact_GUC(false, level)`).
    pub fn pop_restricted(&mut self, level: usize) {
        self.restricted = self.restricted.saturating_sub(1);
        self.at_eoxact(false, level, true);
        self.level = level - 1;
    }

    /// The function that pushed `level` ends: its SET clauses' values go; what it SET
    /// itself joins the enclosing level (`AtEOXact_GUC(true, level)`).
    pub fn pop_nest(&mut self, level: usize) {
        self.at_eoxact(true, level, true);
        self.level = level - 1;
    }

    /// An exception block's subtransaction begins inside a routine; returns its level.
    pub fn subxact_enter(&mut self) -> usize {
        self.push_nest()
    }

    /// That subtransaction ends (committed, or rolled back).
    pub fn subxact_leave(&mut self, level: usize, commit: bool) {
        self.at_eoxact(commit, level, false);
        self.level = level - 1;
    }

    /// A savepoint (subtransaction) began; `depth`: open savepoints now.
    pub fn subxact_begin(&mut self, depth: usize) {
        self.level = depth + 1;
    }

    /// Savepoints released (their changes join the enclosing level); `depth`: those left.
    pub fn subxact_commit(&mut self, depth: usize) {
        self.at_eoxact(true, depth + 2, false);
        self.level = depth + 1;
    }

    /// Rolled back to a savepoint (or out of one); `depth`: open savepoints now.
    pub fn subxact_abort(&mut self, depth: usize) {
        self.at_eoxact(false, depth + 1, false);
        self.level = depth + 1;
    }

    /// RESET ALL: every parameter that RESET ALL covers goes back to its default.
    pub fn reset_all(&mut self) {
        self.reset_all_in(false);
    }

    pub fn reset_all_in(&mut self, in_txn: bool) {
        let mut names: Vec<String> = self
            .values
            .keys()
            .filter(|n| self.def(n).is_none_or(|d| !d.flag("NO_RESET_ALL")))
            .cloned()
            .collect();
        // (ResetAllOptions walks guc_nondef_list: the order each left its default.)
        names.sort_by_cached_key(|n| (self.reset_rank(n), n.clone()));
        self.order.clear();
        if !names.is_empty() {
            self.derived = DerivedCache::default();
        }
        for n in names {
            if in_txn {
                self.push_old(&n, StackState::Set);
            }
            if REPORTED.contains(&n.as_str()) {
                self.changed.push(n.clone());
            }
            if self.def(&n).is_some() || self.defaults.contains_key(&n) {
                self.values.remove(&n);
                self.assigned(&n, true);
            } else {
                self.bare(n);
            }
        }
    }

    /// A placeholder without a value stays: its default, which is none (`reserve_prefix`), shows as empty.
    fn bare(&mut self, name: String) {
        self.values.remove(&name);
        self.defaults.insert(name, String::new());
    }

    /// A session SET of `name`: at guc_nondef_list's tail unless it is there already.
    fn note_set(&mut self, name: &str) {
        if !self.order.iter().any(|n| n == name) {
            self.order.push(name.to_string());
        }
    }

    /// Where `name` is in guc_nondef_list: the configuration file's parameters (the
    /// reference image's postgresql.conf sets datestyle, then timezone) and client_encoding
    /// (CheckMyDatabase) from the start, then the startup packet's, the role's and database's,
    /// then the session's SETs in order.
    fn reset_rank(&self, name: &str) -> (usize, usize) {
        const START: [&str; 3] = ["DateStyle", "TimeZone", "client_encoding"];
        if let Some(i) = START.iter().position(|s| *s == name) {
            return (0, i);
        }
        if let Some(i) = self.client.iter().position(|s| s == name) {
            return (1, i);
        }
        if self.defaults.contains_key(name) {
            return (2, 0);
        }
        (3, self.order.iter().position(|s| s == name).unwrap_or(usize::MAX))
    }

    /// Whether a transaction's changes are pending (`end_transaction` has something to do).
    pub fn in_transaction(&self) -> bool {
        !self.stack.is_empty() || self.txn_view.is_some() || self.txn_start.is_some() || self.level != 1
    }

    /// An error aborts the (sub)transaction at the current nest level (AbortTransaction /
    /// AbortSubTransaction's AtEOXact_GUC(false, level)): its changes are undone now, while
    /// the failed block waits for its ROLLBACK.
    pub fn abort_level(&mut self) {
        self.at_eoxact(false, self.level, false);
    }

    /// Transaction end: undo SET LOCAL, and on abort undo every SET made in the transaction.
    pub fn end_transaction(&mut self, committed: bool) {
        if self.stack.is_empty() && self.txn_view.is_some() {
            // Just `start_transaction`'s SET LOCALs, still out of `values`: nothing to undo.
            self.txn_view = None;
        } else if self.stack.is_empty()
            && let Some((_, priors)) = self.txn_start.take()
        {
            // Just `start_transaction`'s SET LOCALs: what `at_eoxact` does with their entries.
            for (name, prior) in TXN_START.iter().zip(priors) {
                match prior {
                    Some(v) => {
                        self.values.insert(name.to_string(), v);
                    }
                    None => {
                        self.values.remove(*name);
                    }
                }
            }
        } else {
            self.at_eoxact(committed, 1, false);
        }
        self.level = 1;
    }

    pub fn bool(&self, name: &str) -> bool {
        self.get_str(name).is_some_and(|v| v == "on")
    }

    pub fn int(&self, name: &str) -> i64 {
        self.get_str(name).and_then(|v| v.parse().ok()).unwrap_or(0)
    }

    /// `int("statement_timeout")`.
    pub fn statement_timeout(&self) -> i64 {
        self.derived().statement_timeout
    }

    /// `int("max_stack_depth")`.
    pub fn max_stack_depth(&self) -> i64 {
        self.derived().max_stack_depth
    }

    /// A new transaction's isolation level and read-only status, by default.
    pub fn default_txn(&self) -> (crate::txn::Isolation, bool) {
        self.derived().default_txn
    }

    /// `int("lock_timeout")`.
    pub fn lock_timeout(&self) -> i64 {
        self.derived().lock_timeout
    }

    /// The settings every message or statement reads (`Hot`).
    pub fn hot(&self) -> &Hot {
        &self.derived().hot
    }

    /// How the scanner reads string literals under these settings.
    pub fn lex_opts(&self) -> crate::sql::scs::LexOpts {
        self.derived().lex
    }

    pub fn search_path(&self, user: &str) -> Vec<String> {
        self.derived()
            .search_path
            .iter()
            .map(|s| s.as_deref().unwrap_or(user).to_string())
            .collect()
    }

    /// The search path of the session in proc array slot `slot`: `search_path` with `$user` as `user`, and
    /// `pg_temp` as the session's temporary schema (`temp`; first when not listed).
    pub fn session_search_path(
        &self,
        user: &str,
        slot: i32,
        temp: impl FnOnce() -> String,
    ) -> crate::catalog::names::RawPath {
        let d = self.derived();
        let mut memo = d.path_memo.0.lock();
        if let Some((u, p, path)) = &*memo
            && u == user
            && *p == slot
        {
            return path.clone();
        }
        let mut path = self.search_path(user);
        let temp = temp();
        match path.iter().position(|s| s == "pg_temp") {
            Some(i) => path[i] = temp,
            None => path.insert(0, temp),
        }
        let path: crate::catalog::names::RawPath = path.into();
        *memo = Some((user.to_string(), slot, path.clone()));
        path
    }

    pub fn timezone(&self) -> TimeZone {
        self.derived().fmt.tz.clone()
    }

    /// How values are rendered as text under these settings (no names), and read: `clock` is the transaction's that reads any, or
    /// `Clock::NONE` where they are only written.
    pub fn format_ctx(&self, clock: crate::types::datetime::Clock) -> FormatCtx {
        FormatCtx { clock, ..self.derived().fmt.clone() }
    }

    /// (client_encoding, server_encoding) as encoding ids, as `format_ctx` has them.
    pub fn encodings(&self) -> (i32, i32) {
        let f = &self.derived().fmt;
        (f.client_encoding, f.server_encoding)
    }

    fn build_format_ctx(&self) -> FormatCtx {
        FormatCtx {
            tz: self
                .get_str("TimeZone")
                .and_then(TimeZone::parse)
                .unwrap_or_default(),
            interval_style: match self.get_str("IntervalStyle") {
                Some("postgres_verbose") => IntervalStyle::PostgresVerbose,
                Some("sql_standard") => IntervalStyle::SqlStandard,
                Some("iso_8601") => IntervalStyle::Iso8601,
                _ => IntervalStyle::Postgres,
            },
            date_style: crate::types::datetime::DateStyle::parse(
                self.get_str("DateStyle").unwrap_or_default(),
            ),
            extra_float_digits: self.int("extra_float_digits") as i32,
            bytea_hex: self.get_str("bytea_output") != Some("escape"),
            xml_document: self.get_str("xmloption") == Some("document"),
            xml_binary_hex: self.get_str("xmlbinary") == Some("hex"),
            tz_abbrevs: match self.get_str("timezone_abbreviations") {
                Some("Australia") => "Australia",
                Some("India") => "India",
                _ => "Default",
            },
            client_encoding: self
                .get_str("client_encoding")
                .and_then(crate::types::encnames::encoding_id)
                .unwrap_or(crate::types::mbconv::UTF8),
            server_encoding: self
                .get_str("server_encoding")
                .and_then(crate::types::encnames::encoding_id)
                .unwrap_or(crate::types::mbconv::UTF8),
            ..FormatCtx::default()
        }
    }

    /// Rows for pg_settings / SHOW ALL (those not hidden from them), by name.
    pub fn all(&self) -> Vec<SettingRow> {
        table()
            .defs
            .iter()
            // (PL/pgSQL's parameters are there once it is loaded, as an extension library's.)
            .filter(|d| !d.flag("NO_SHOW_ALL") && self.def(d.name).is_some())
            .filter(|d| !d.name.starts_with("plpgsql.") || self.module_loaded("plpgsql"))
            .map(|d| {
                let raw = self.get_raw(d.name).unwrap_or_default();
                let (unit, vartype) = match d.kind {
                    Kind::Bool => (None, "bool"),
                    Kind::Int(u) => (u.name(), "integer"),
                    Kind::Real(u) => (u.name(), "real"),
                    Kind::Enum(_) => (None, "enum"),
                    Kind::Str => (None, "string"),
                };
                let setting = match d.kind {
                    Kind::Real(_) => format_g(raw.parse().unwrap_or(0.0)),
                    // (Their show hooks': show_archive_command, show_tcp_keepalives_*.)
                    _ if d.name == "archive_command" || d.name.starts_with("tcp_keepalives_") => self.show_value(d.name),
                    Kind::Int(_) if d.name.ends_with("_mode") || d.name == "unix_socket_permissions" => {
                        Self::shown(d, &raw)
                    }
                    _ => raw.clone(),
                };
                let ranged = matches!(d.kind, Kind::Int(_) | Kind::Real(_));
                let filed = self.file.values.get(d.name);
                let reset = self
                    .defaults
                    .get(d.name)
                    .or_else(|| self.config.get(d.name))
                    .or_else(|| filed.map(|f| &f.value))
                    .cloned()
                    .unwrap_or_else(|| d.default.to_string());
                let reset = match d.kind {
                    Kind::Real(_) => format_g(reset.parse().unwrap_or(0.0)),
                    _ => reset,
                };
                // (Each transaction sets these, PGC_S_OVERRIDE.)
                let source = if TXN_START.contains(&d.name) {
                    "override"
                } else if self.values.contains_key(d.name) {
                    "session"
                } else if self.defaults.contains_key(d.name) && self.client.iter().any(|c| c == d.name) {
                    "client"
                } else if self.defaults.contains_key(d.name) {
                    "user"
                } else if self.argv.contains(&d.name) {
                    "command line"
                } else if filed.is_some() && !self.config.contains_key(d.name) {
                    "configuration file"
                } else {
                    d.source
                };
                let sourcefile = filed
                    .filter(|_| source == "configuration file")
                    .map(|f| (f.file, f.line));
                SettingRow {
                    name: d.name.to_string(),
                    shown: if d.name == "archive_command" { self.show_value(d.name) } else { Self::shown(d, &raw) },
                    setting,
                    unit,
                    category: d.category,
                    short_desc: d.desc,
                    extra_desc: (!d.extra_desc.is_empty()).then_some(d.extra_desc),
                    context: d.context.name(),
                    vartype,
                    source: source.to_string(),
                    min_val: ranged.then_some(d.min_s),
                    max_val: ranged.then_some(d.max_s),
                    enumvals: match d.kind {
                        Kind::Enum(v) => Some(v),
                        _ => None,
                    },
                    boot_val: d.boot.to_string(),
                    reset_val: reset,
                    sourcefile,
                    pending_restart: self.file.pending_restart.contains(&d.name)
                        || self.pending.contains(&d.name),
                }
            })
            .collect()
    }

    pub fn show_value(&self, name: &str) -> String {
        self.show(name).unwrap_or_default()
    }
}

/// Whether a message of this severity reaches the client under `client_min_messages`
/// (INFO always does).
pub fn notice_wanted(st: &Settings, sev: crate::error::Severity) -> bool {
    use crate::error::Severity as S;
    let rank = match sev {
        S::Info => return true,
        S::Debug => 4,
        S::Log => 5,
        S::Notice => 6,
        S::Warning => 7,
        S::Error | S::Fatal => 8,
    };
    let min_rank = match st.get_str("client_min_messages") {
        Some("debug5") => 0,
        Some("debug4") => 1,
        Some("debug3") => 2,
        Some("debug2") => 3,
        Some("debug1" | "debug") => 4,
        Some("log") => 5,
        Some("warning") => 7,
        Some("error") => 8,
        _ => 6,
    };
    rank >= min_rank
}

/// Split a search_path value into schema names, expanding `$user`.
/// A list parameter's items (SplitIdentifierString, without its case folding): comma
/// separated, double quotes removed.
pub fn parse_list(v: &str) -> Vec<String> {
    v.split(',').map(|s| s.trim().trim_matches('"').to_string()).collect()
}

pub fn parse_search_path(v: &str, user: &str) -> Vec<String> {
    search_path_items(v)
        .into_iter()
        .map(|s| s.unwrap_or_else(|| user.to_string()))
        .collect()
}

/// A search_path value's schema names (None: `$user`).
fn search_path_items(v: &str) -> Vec<Option<String>> {
    // SplitIdentifierString: commas outside double quotes separate the names; a quoted one
    // keeps its case (and its commas), "" in it standing for ".
    let mut out = Vec::new();
    let mut chars = v.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek().is_none() {
            break;
        }
        let mut name = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            while let Some(c) = chars.next() {
                if c == '"' {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        name.push('"');
                    } else {
                        break;
                    }
                } else {
                    name.push(c);
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ',' || c.is_whitespace() {
                    break;
                }
                name.push(c.to_ascii_lowercase());
                chars.next();
            }
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek() == Some(&',') {
            chars.next();
        }
        if !name.is_empty() {
            out.push((name != "$user").then_some(name));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units() {
        let mut s = Settings::new();
        s.set("statement_timeout", Some("5000"), false, false)
            .unwrap();
        assert_eq!(s.show("statement_timeout").unwrap(), "5s");
        s.set("statement_timeout", Some("1min"), false, false)
            .unwrap();
        assert_eq!(s.show("statement_timeout").unwrap(), "1min");
        s.set("work_mem", Some("64MB"), false, false).unwrap();
        assert_eq!(s.show("work_mem").unwrap(), "64MB");
        assert_eq!(s.show("work_mem").unwrap(), "64MB");
        assert!(s.set("nope", Some("1"), false, false).is_err());
        s.set("my.custom", Some("x"), false, false).unwrap();
        assert_eq!(s.show("my.custom").unwrap(), "x");
        s.set_command_line("My.Custom", "startup");
        assert_eq!(s.show("my.custom").unwrap(), "x");
        s.set("my.custom", None, false, false).unwrap();
        assert_eq!(s.show("MY.CUSTOM").unwrap(), "startup");
        s.set("my.custom", Some("local"), true, true).unwrap();
        s.end_transaction(true);
        assert_eq!(s.show("my.custom").unwrap(), "startup");
        s.set("my.custom", Some("session"), false, false).unwrap();
        s.reset_all();
        assert_eq!(s.show("my.custom").unwrap(), "startup");
    }

    #[test]
    fn local_and_rollback() {
        let mut s = Settings::new();
        s.set("application_name", Some("a"), false, false).unwrap();
        s.set("application_name", Some("b"), true, true).unwrap();
        assert_eq!(s.show("application_name").unwrap(), "b");
        s.end_transaction(true);
        assert_eq!(s.show("application_name").unwrap(), "a");
        s.set("application_name", Some("c"), false, true).unwrap();
        s.end_transaction(false);
        assert_eq!(s.show("application_name").unwrap(), "a");
    }

    /// A function's SET clause, called for each row of a statement: the values come back, a refused one leaves nothing, and
    /// what there is to report doesn't grow with the calls.
    #[test]
    fn saved_for_a_function() {
        let mut s = Settings::new();
        s.set("search_path", Some("a"), false, false).unwrap();
        s.changed.clear();
        for _ in 0..1000 {
            let level = s.push_nest();
            s.set_saved("Search_Path", "pg_catalog", true).unwrap();
            s.set_saved("my.custom", "x", true).unwrap();
            assert_eq!((s.show("search_path").unwrap(), s.show("my.custom").unwrap()), ("pg_catalog".into(), "x".into()));
            assert!(s.set_saved("work_mem", "nothing", true).is_err());
            s.pop_nest(level);
            assert_eq!(s.show("search_path").unwrap(), "a");
        }
        assert_eq!(s.changed, ["search_path"]);
        assert!(s.stack.is_empty());
    }
}
