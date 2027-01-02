//! Run the engine as a standalone Postgres-compatible server:
//!
//!     roll-engine --data .roll/engine --listen 127.0.0.1:5433 --password secret
//!     psql "postgres://postgres:secret@127.0.0.1:5433/postgres"

use clap::Parser;
use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::configuration::Profile;
use pg_engine::server::{AuthMethod, ServerOptions};
use std::path::PathBuf;
use std::time::Duration;

// The engine allocates per row and per value; mimalloc does that markedly faster than the
// system allocator, from many sessions' threads at once (BENCH.md). Embedders choose their
// own global allocator.
#[cfg(not(feature = "heapprof"))]
#[global_allocator]
static GLOBAL: Memory = Memory;

/// mimalloc; but the largest blocks are the C library's, each a mapping of its own: one grows in place, where mimalloc takes the new
/// one whole beside it, and is the system's again at once. And it says when a large block grows (`pg_engine::lastnet`).
#[cfg(not(feature = "heapprof"))]
struct Memory;

/// Blocks of so many bytes are the C library's (by their layout, which whoever frees or grows one gives again).
#[cfg(not(feature = "heapprof"))]
const MAPPED: usize = 8 << 20;

// SAFETY: each block comes from, grows in and goes back to one of two allocators, by its layout's size alone.
#[cfg(not(feature = "heapprof"))]
unsafe impl std::alloc::GlobalAlloc for Memory {
    #[inline]
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        // (Any block of mimalloc's is aligned to 8 bytes: nearly all of ours need no more, and its way for others is longer.)
        if l.size() < MAPPED && l.align() <= 8 { unsafe { mapped::mi_malloc(l.size()).cast() } } else { unsafe { mapped::alloc(l) } }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, l: std::alloc::Layout) -> *mut u8 {
        if l.size() < MAPPED && l.align() <= 8 { unsafe { mapped::mi_zalloc(l.size()).cast() } } else { unsafe { mapped::alloc_zeroed(l) } }
    }

    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        if l.size() >= MAPPED { unsafe { mapped::dealloc(p, l) } } else { unsafe { mimalloc::MiMalloc.dealloc(p, l) } }
    }

    #[inline]
    unsafe fn realloc(&self, p: *mut u8, l: std::alloc::Layout, n: usize) -> *mut u8 {
        if n < pg_engine::lastnet::LARGE && l.size() < MAPPED { unsafe { mimalloc::MiMalloc.realloc(p, l, n) } } else { unsafe { mapped::realloc(p, l, n) } }
    }
}

#[cfg(not(feature = "heapprof"))]
mod mapped {
    use super::{MAPPED, Memory};
    use std::alloc::{GlobalAlloc, Layout, System};

    unsafe extern "C" {
        pub fn mi_malloc(size: usize) -> *mut std::ffi::c_void;
        pub fn mi_zalloc(size: usize) -> *mut std::ffi::c_void;
    }

    #[cold]
    pub unsafe fn alloc(l: Layout) -> *mut u8 {
        if l.size() >= MAPPED { unsafe { System.alloc(l) } } else { unsafe { mimalloc::MiMalloc.alloc(l) } }
    }

    #[cold]
    pub unsafe fn alloc_zeroed(l: Layout) -> *mut u8 {
        if l.size() >= MAPPED { unsafe { System.alloc_zeroed(l) } } else { unsafe { mimalloc::MiMalloc.alloc_zeroed(l) } }
    }

    #[cold]
    pub unsafe fn dealloc(p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }

    /// A large block grows or shrinks: in its allocator, or from one to the other.
    #[cold]
    pub unsafe fn realloc(p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        if n > l.size() {
            pg_engine::lastnet::grew(n);
        }
        match (l.size() >= MAPPED, n >= MAPPED) {
            (true, true) => unsafe { System.realloc(p, l, n) },
            (false, false) => unsafe { mimalloc::MiMalloc.realloc(p, l, n) },
            _ => {
                // SAFETY: the caller's: `n` isn't 0, nor too large for the alignment.
                let new = unsafe { Memory.alloc(Layout::from_size_align_unchecked(n, l.align())) };
                if !new.is_null() {
                    unsafe {
                        std::ptr::copy_nonoverlapping(p, new, l.size().min(n));
                        Memory.dealloc(p, l);
                    }
                }
                new
            }
        }
    }
}

// A sampling heap profile of where memory goes (`ROLL_HEAPPROF`, see the module).
#[cfg(feature = "heapprof")]
#[path = "roll-engine/heapprof.rs"]
mod heapprof;
#[cfg(feature = "heapprof")]
#[global_allocator]
static GLOBAL: heapprof::Prof = heapprof::Prof;

/// `--version`: the build profile too, which the regress harness records with a run (a few
/// limits depend on frame sizes, so on the profile).
const VERSION: &str = if cfg!(debug_assertions) {
    concat!(env!("CARGO_PKG_VERSION"), " (debug build)")
} else {
    concat!(env!("CARGO_PKG_VERSION"), " (release build)")
};

#[derive(Parser)]
#[command(about = "roll's Postgres-compatible database server", version = VERSION)]
struct Args {
    /// Data directory (one subdirectory per database).
    #[arg(long, default_value = ".roll/engine")]
    data: PathBuf,
    #[arg(long, default_value = "127.0.0.1:5433")]
    listen: String,
    /// Write the address it listens on (`--listen` with port 0 takes a free one) to this file
    /// once it answers.
    #[arg(long, value_name = "FILE")]
    addr_file: Option<PathBuf>,
    /// Superuser name.
    #[arg(long, default_value = "postgres")]
    user: String,
    /// Superuser password (SCRAM-SHA-256). Without it, connections are trusted.
    #[arg(long, env = "ROLL_ENGINE_PASSWORD")]
    password: Option<String>,
    /// How clients authenticate, as a pg_hba method: trust, password, md5 or scram-sha-256
    /// (default: scram-sha-256 with --password, else trust).
    #[arg(long, value_parser = |s: &str| AuthMethod::parse(s).ok_or("trust, password, md5 or scram-sha-256"))]
    auth: Option<AuthMethod>,
    /// Block cache shared by all databases, in MiB (default: 3/16 of available memory,
    /// at least 64 MiB; or three quarters of --memory-budget-mb).
    #[arg(long)]
    cache_mb: Option<usize>,
    /// Parse trees, statement templates and PL/pgSQL compiles shared by all sessions, in MiB
    /// (default: 1/16 of available memory, 36 MiB to 1 GiB; or a quarter of --memory-budget-mb).
    #[arg(long)]
    plan_cache_mb: Option<usize>,
    /// What the caches shared by all sessions may hold together, in MiB: the block cache and
    /// the plan caches, 3 : 1 (--cache-mb or --plan-cache-mb, when given, set that part).
    #[arg(long)]
    memory_budget_mb: Option<usize>,
    /// Close a database this many seconds after its last session ends (default: keep open).
    #[arg(long)]
    idle_close_secs: Option<u64>,
    /// A database writes its files holding dead entries (a big DELETE's, marked by the
    /// compaction after it) again by itself once their dead entries are this percent of all
    /// its entries, at a moment no statement runs (default 20; 0: not for that alone).
    /// VACUUM of a table always writes the table's files again, as PostgreSQL's returns space.
    #[arg(long, value_name = "PERCENT")]
    reclaim_dead_percent: Option<u32>,
    /// ... or once it has had no commit and no running statement for this many seconds
    /// (default 300; 0: never).
    #[arg(long, value_name = "SECS")]
    reclaim_idle_secs: Option<u64>,
    /// Don't fsync the WAL on commit (faster, loses the last commits on a crash).
    #[arg(long)]
    no_sync: bool,
    /// Let the roles PostgreSQL allows read and write server files (pg_read_file, pg_ls_dir,
    /// server-side lo_import/lo_export, COPY to or from a file), inside this directory only:
    /// relative paths are resolved against it, others must be in it. Off by default (refused
    /// for every role). For development and testing.
    #[arg(long, value_name = "DIR")]
    allow_server_files: Option<PathBuf>,
    /// Let the roles PostgreSQL allows (superusers, pg_execute_server_program) run programs
    /// on the server: COPY ... FROM / TO PROGRAM and file_fdw's `program` option, through
    /// the shell, in the --allow-server-files directory (else the data directory). Off by
    /// default (refused for every role). For development and testing.
    #[arg(long)]
    allow_server_programs: bool,
    /// Libraries to preload (comma-separated, as `shared_preload_libraries`):
    /// `pg_stat_statements` collects statement statistics from server start.
    #[arg(long, value_name = "LIBS", value_delimiter = ',')]
    shared_preload_libraries: Vec<String>,
    /// initdb's locale options, used when the data directory is new (an existing one keeps
    /// its own). The default is initdb's `--locale=C --encoding=UTF8`, the reference's.
    #[command(flatten)]
    initdb: InitdbArgs,
    /// Let dblink and postgres_fdw connect to these destinations (comma-separated): `local`
    /// (this server, reached without a host as through PostgreSQL's Unix socket),
    /// `host[:port]`, `*[:port]` (any host), `addr/bits` (a network). PostgreSQL's own rules
    /// (password_required, non-superusers authenticating with a password) still apply. Off
    /// by default: every outbound connection is refused.
    #[arg(long, value_name = "LIST", value_delimiter = ',')]
    allow_outbound: Vec<String>,
    /// max_prepared_transactions: how many transactions may be prepared at once for
    /// two-phase commit (PREPARE TRANSACTION). 0, the default as in PostgreSQL, disables it.
    #[arg(long, value_name = "N", default_value_t = 0)]
    max_prepared_transactions: usize,
    /// Store every database's catalog as builds of catalog format 1 (before round 19's
    /// comment records) read it, then exit: run it after a clean shutdown, before starting an
    /// older build on the data directory.
    #[arg(long)]
    downgrade_catalog: bool,
    /// List what the databases store of tables and indexes their catalogs don't have, then exit:
    /// a table that was lost, not dropped. Give it a copy of the data directory, made while the
    /// server is stopped: it opens it as a server does, which recovers it and writes to it.
    /// Repairs nothing.
    #[arg(long)]
    find_lost_tables: bool,
    /// A run-time parameter, as `postgres -c name=value` (repeatable): above
    /// postgresql.conf and ALTER SYSTEM's postgresql.auto.conf, pg_settings' "command line".
    #[arg(short = 'c', long = "set", value_name = "NAME=VALUE", value_parser = parse_setting)]
    settings: Vec<(String, String)>,
    /// For tools/bench/lsm-states.sh, which measures reads in states a load does not leave: a
    /// memtable is frozen at this many KiB (default: by memory, 8 to 32 MiB) ...
    #[arg(long, hide = true, value_name = "KIB")]
    memtable_kb: Option<usize>,
    /// ... and a frozen memtable is written this many milliseconds after it could be.
    #[arg(long, hide = true, value_name = "MS")]
    flush_delay_ms: Option<u64>,
    /// Client authentication rules in pg_hba.conf's format, read again by pg_reload_conf
    /// and SIGHUP (shown by pg_hba_file_rules). Without it (or --hba), every connection
    /// authenticates with --auth.
    #[arg(long, value_name = "FILE")]
    hba_file: Option<PathBuf>,
    /// A pg_hba.conf line (repeatable; when there's no --hba-file), e.g.
    /// `--hba "host all all 127.0.0.1/32 trust" --hba "host all all all scram-sha-256"`.
    #[arg(long = "hba", value_name = "RULE")]
    hba_lines: Vec<String>,
    /// User name maps in pg_ident.conf's format (pg_ident_file_mappings).
    #[arg(long, value_name = "FILE")]
    ident_file: Option<PathBuf>,
}

/// The defaults, then explicit cache and database-lifetime overrides.
fn profile(a: &Args) -> anyhow::Result<Profile> {
    // Reject saved selectors before opening or changing the data directory. A placeholder
    // GUC must not appear to select a resource policy that no longer exists.
    for (name, _) in &a.settings {
        reject_removed_mode(name)?;
    }
    let auto = std::fs::read_to_string(a.data.join(pg_engine::sysconf::AUTO_NAME)).unwrap_or_default();
    for item in pg_engine::sysconf::parse(&auto, pg_engine::sysconf::AUTO_FILE) {
        if let Some(name) = item.name {
            reject_removed_mode(&name)?;
        }
    }
    pg_engine::configuration::set_given_memory(a.memory_budget_mb);
    let mut p = Profile::new(pg_engine::configuration::server_memory());
    // (As it was: a compute on roll's servers has its node's. By its own size it would write its L0 files four times as often.)
    p.memtable_bytes = Profile::new(pg_engine::configuration::node_memory().0).memtable_bytes;
    if let Some(b) = a.memory_budget_mb {
        p.cache_bytes = (b * 3 / 4) << 20;
        p.plan_cache_bytes = (b / 4) << 20;
        p.models_bytes = b << 20;
    }
    if let Some(mb) = a.cache_mb {
        p.cache_bytes = mb << 20;
    }
    if let Some(mb) = a.plan_cache_mb {
        p.plan_cache_bytes = mb << 20;
    }
    if let Some(s) = a.idle_close_secs {
        p.idle_close = Duration::from_secs(s);
    }
    Ok(p)
}

fn reject_removed_mode(name: &str) -> anyhow::Result<()> {
    if name.eq_ignore_ascii_case("roll.engine_mode") {
        anyhow::bail!(pg_engine::session::settings::REMOVED_ENGINE_MODE);
    }
    Ok(())
}

fn parse_setting(s: &str) -> Result<(String, String), String> {
    let (k, v) = s.split_once('=').ok_or("NAME=VALUE")?;
    Ok((k.trim().replace('-', "_"), v.to_string()))
}

/// initdb's locale and encoding options.
#[derive(clap::Args)]
struct InitdbArgs {
    /// Default locale of new databases (each --lc-* not given, and the ICU or builtin locale).
    #[arg(long, default_value = "C")]
    locale: String,
    #[arg(long)]
    lc_collate: Option<String>,
    #[arg(long)]
    lc_ctype: Option<String>,
    #[arg(long)]
    lc_messages: Option<String>,
    #[arg(long)]
    lc_monetary: Option<String>,
    #[arg(long)]
    lc_numeric: Option<String>,
    #[arg(long)]
    lc_time: Option<String>,
    /// libc, icu or builtin.
    #[arg(long)]
    locale_provider: Option<String>,
    #[arg(long)]
    icu_locale: Option<String>,
    /// C, C.UTF-8 or PG_UNICODE_FAST.
    #[arg(long)]
    builtin_locale: Option<String>,
    #[arg(long)]
    icu_rules: Option<String>,
    /// Server encoding (UTF8 only).
    #[arg(long, short = 'E', default_value = "UTF8")]
    encoding: String,
}

impl InitdbArgs {
    fn options(self) -> pg_engine::types::collation::dblocale::InitdbLocale {
        pg_engine::types::collation::dblocale::InitdbLocale {
            locale: Some(self.locale),
            lc_collate: self.lc_collate,
            lc_ctype: self.lc_ctype,
            lc_messages: self.lc_messages,
            lc_monetary: self.lc_monetary,
            lc_numeric: self.lc_numeric,
            lc_time: self.lc_time,
            provider: self.locale_provider,
            icu_locale: self.icu_locale,
            builtin_locale: self.builtin_locale,
            icu_rules: self.icu_rules,
            encoding: Some(self.encoding),
        }
    }
}

/// The data directory, held by this process alone until it ends (a killed one's lock goes with
/// it; the file stays, and says nothing). Opening a directory writes to it, for
/// `--find-lost-tables` too: beside a running server, that took the server's WAL files, and the
/// rows in them were gone at its next recovery. `existing`: it must be one already.
///
/// The lock is the file's own (flock), so it holds between containers that share the directory
/// on one machine. Where the file system has none, the server starts without it, as before.
fn hold_data_dir(dir: &std::path::Path, existing: bool) -> anyhow::Result<std::fs::File> {
    use std::fs::TryLockError;
    if existing && !dir.join("databases.json").exists() {
        anyhow::bail!("{} is not a data directory", dir.display());
    }
    std::fs::create_dir_all(dir)?;
    let f = std::fs::File::options().create(true).append(true).open(dir.join("roll-engine.lock"))?;
    match f.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => anyhow::bail!("data directory {} is in use by another roll-engine", dir.display()),
        Err(TryLockError::Error(e)) if matches!(e.raw_os_error(), Some(libc::ENOTSUP | libc::ENOSYS | libc::ENOLCK | libc::EINVAL)) => {
            eprintln!("warning: the file system of {} has no locks ({e}): make sure no other roll-engine uses it", dir.display());
        }
        Err(TryLockError::Error(e)) => return Err(e.into()),
    }
    Ok(f)
}

fn main() -> anyhow::Result<()> {
    #[cfg(feature = "heapprof")]
    heapprof::start();
    idle::setup();
    raise_open_files();
    tracing_subscriber::fmt()
        .with_env_filter(
            // (stderr is the server log's, PostgreSQL's lines: the engine's own tracing shows
            // warnings unless RUST_LOG asks for more.)
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let a = Args::parse();
    let profile = profile(&a)?;
    pg_engine::server::set_wait_spin(profile.wait_spin);
    // --listen is `postgres -h host -p port`: listen_addresses is the host as given (the port
    // is the one bound, which sessions read from the listener).
    if a.settings.iter().any(|(k, _)| k == "port" || k == "listen_addresses") {
        anyhow::bail!("port and listen_addresses are set by --listen");
    }
    let mut settings = a.settings;
    if let Some((host, _)) = a.listen.rsplit_once(':') {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        settings.push(("listen_addresses".into(), host.to_string()));
    }
    let auth = a.auth.unwrap_or(if a.password.is_some() {
        AuthMethod::ScramSha256
    } else {
        AuthMethod::Trust
    });
    let data_dir = a.data.clone();
    pg_engine::lru::set_plan_cache_bytes(profile.plan_cache_bytes);
    pg_engine::lru::set_models_ahead_bytes(profile.models_bytes);
    pg_engine::lru::bound_models_by_memory();
    pg_engine::lastnet::watch(idle::trim);
    let defaults = pg_engine::storage::Reclaim::default();
    pg_engine::storage::set_reclaim(
        a.reclaim_dead_percent.unwrap_or(defaults.dead_percent),
        match a.reclaim_idle_secs {
            None => defaults.idle,
            Some(0) => Duration::MAX,
            Some(s) => Duration::from_secs(s),
        },
    );
    if let Some(ms) = a.flush_delay_ms {
        pg_engine::storage::set_flush_delay(Duration::from_millis(ms));
    }
    let _held = hold_data_dir(&a.data, a.find_lost_tables)?;
    let engine = Engine::open(EngineOptions {
        data_dir: a.data,
        cache_bytes: profile.cache_bytes,
        memtable_bytes: a.memtable_kb.map_or(profile.memtable_bytes, |kb| kb << 10),
        sync: !a.no_sync,
        idle_close: profile.idle_close,
        superuser: a.user,
        password: a.password,
        server_files: a.allow_server_files,
        server_programs: a.allow_server_programs,
        shared_preload_libraries: a.shared_preload_libraries,
        locale: a.initdb.options(),
        outbound: a.allow_outbound,
        max_prepared_transactions: a.max_prepared_transactions,
        settings,
        auth_files: pg_engine::sysconf::AuthFiles {
            hba_file: a.hba_file,
            hba_lines: a.hba_lines,
            ident_file: a.ident_file,
        },
    })?;
    if a.downgrade_catalog {
        for name in engine.downgrade_catalogs()? {
            println!("{name}: catalog stored in format 1");
        }
        engine.shutdown();
        return Ok(());
    }
    if a.find_lost_tables {
        let lost = engine.lost_tables()?;
        lost.iter().for_each(|l| println!("{l}"));
        println!("{} found", lost.len());
        engine.shutdown();
        return Ok(());
    }
    // The postmaster's signals: SIGTERM a smart shutdown (sessions run to their end, new
    // connections are refused), SIGINT a fast one (sessions end now), both with a shutdown
    // checkpoint (sequences keep their positions); SIGQUIT an immediate one (no checkpoint:
    // the next start recovers, as after a crash). A later, more urgent signal takes over.
    // SIGHUP reloads the configuration files.
    {
        let engine = engine.clone();
        std::thread::spawn(move || {
            use pg_engine::log::lifecycle::{self, Shutdown};
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build();
            let Ok(rt) = rt else { return };
            let mode = rt.block_on(async {
                use tokio::signal::unix::{SignalKind, signal};
                let (Ok(mut term), Ok(mut int), Ok(mut quit), Ok(mut hup)) = (
                    signal(SignalKind::terminate()),
                    signal(SignalKind::interrupt()),
                    signal(SignalKind::quit()),
                    signal(SignalKind::hangup()),
                ) else {
                    return None;
                };
                let mut mode: Option<Shutdown> = None;
                let mut tick = tokio::time::interval(Duration::from_millis(20));
                loop {
                    let asked = tokio::select! {
                        _ = term.recv() => Some(Shutdown::Smart),
                        _ = int.recv() => Some(Shutdown::Fast),
                        _ = quit.recv() => Some(Shutdown::Immediate),
                        // SIGHUP: the configuration files again, as pg_reload_conf().
                        _ = hup.recv() => {
                            let conf = engine.server_conf();
                            let logs = conf.reload();
                            let files = conf.loaded();
                            for m in logs {
                                pg_engine::log::postmaster(Some(&files), pg_engine::error::Severity::Log, &m);
                            }
                            pg_engine::log::collector::reload(engine.command_line_values(), &files);
                            None
                        }
                        _ = tick.tick(), if mode.is_some() => None,
                    };
                    if let Some(m) = asked.filter(|m| mode.is_none_or(|cur| *m > cur)) {
                        mode = Some(m);
                        m.log_request(&engine);
                        engine.refuse_connections();
                        match m {
                            Shutdown::Smart => {}
                            Shutdown::Fast => {
                                engine.terminate_client_backends();
                                engine.hurry_shutdown(Duration::from_secs(10));
                            }
                            Shutdown::Immediate => return Some(m),
                        }
                    }
                    if mode.is_some() && engine.client_backends() == 0 {
                        return mode;
                    }
                }
            });
            match mode {
                Some(Shutdown::Immediate) => quit(&engine),
                Some(_) => {
                    // (What is left may wait for a subscriber: `Engine::hurry_shutdown`.)
                    let late = engine.clone();
                    std::thread::spawn(move || hurry_on_signals(&late));
                    for (cache, f) in pg_engine::lru::footprints() {
                        tracing::info!(
                            cache,
                            entries = f.entries,
                            bytes = f.bytes,
                            capacity = f.capacity,
                            hits = f.hits,
                            misses = f.misses,
                            evictions = f.evictions,
                            "shared cache"
                        );
                    }
                    tracing::info!("shutting down");
                    lifecycle::shutdown(&engine);
                    // (The sessions' sockets close as their clients end them, not with the
                    // process: `server::wait_closed`.)
                    pg_engine::server::wait_closed(Duration::from_millis(500));
                    pg_engine::log::flush();
                    std::process::exit(0);
                }
                None => {}
            }
        });
    }
    let listener = std::net::TcpListener::bind(&a.listen)?;
    tracing::info!(addr = %a.listen, ?auth, "listening");
    // The server log (PostgreSQL's): stderr, or the logging collector's files.
    pg_engine::log::set_sink(Some(pg_engine::log::stderr_sink()));
    let files = engine.server_conf().loaded();
    let argv = engine.command_line_values().to_vec();
    pg_engine::log::set_command_line(&argv);
    if pg_engine::log::collector::wanted_at_start(&argv, &files) {
        let cfg = pg_engine::log::collector::Config::of_server(data_dir.clone(), &argv, &files);
        let f = pg_engine::log::Format::from_files(Some(&files));
        let hint = format!("Future log output will appear in directory \"{}\".", cfg.directory);
        pg_engine::log::write(&f, &pg_engine::log::Who::postmaster(), &pg_engine::log::Message {
            hint: Some(&hint),
            ..pg_engine::log::Message::log("redirecting log output to logging collector process")
        });
        pg_engine::log::flush();
        pg_engine::log::collector::start(cfg)?;
    } else {
        // (A previous run's collector's list of files is stale.)
        let _ = std::fs::remove_file(data_dir.join("current_logfiles"));
    }
    pg_engine::log::lifecycle::starting(&engine);
    pg_engine::log::postmaster(
        Some(&files),
        pg_engine::error::Severity::Log,
        &format!("listening on {} address \"{}\", port {}",
            if listener.local_addr()?.is_ipv4() { "IPv4" } else { "IPv6" },
            listener.local_addr()?.ip(),
            listener.local_addr()?.port()),
    );
    pg_engine::log::lifecycle::startup(&engine);
    pg_engine::log::postmaster(Some(&files), pg_engine::error::Severity::Log, "database system is ready to accept connections");
    if let Some(f) = &a.addr_file {
        // (Whole or not at all: whoever waits for it reads it as soon as it's there.)
        let new = f.with_extension("new");
        std::fs::write(&new, listener.local_addr()?.to_string())?;
        std::fs::rename(&new, f)?;
    }
    pg_engine::server::serve(engine, listener, ServerOptions { auth })?;
    Ok(())
}

/// Disable transparent huge pages, which raised idle memory without a measured speed gain.
/// Allocator collection still returns pages freed by busy or finished threads. A session idle
/// for a while gives back the stack below its wait (`release_stack`).
#[cfg(target_os = "linux")]
mod idle {
    use std::ffi::{c_int, c_ulong, c_void};

    unsafe extern "C" {
        fn prctl(option: c_int, ...) -> c_int;
        fn madvise(addr: *mut c_void, len: usize, advice: c_int) -> c_int;
        // (mimalloc's: the thread's free pages go back to the system.)
        fn mi_collect(force: bool);
    }

    const PR_SET_THP_DISABLE: c_int = 41;
    const MADV_DONTNEED: c_int = 4;

    /// First thing in `main`: pages faulted before the prctl keep their huge pages
    /// (after the arguments were parsed, 100 idle sessions took 32-34 MB; first thing, 31).
    pub fn setup() {
        // (The largest blocks, `Memory`, stay mappings of their own: by itself the C library keeps them in its heap once one was freed,
        // where they grow by being copied.)
        #[cfg(target_env = "gnu")]
        // SAFETY: sets a number of the C library's allocator.
        unsafe {
            libc::mallopt(libc::M_MMAP_THRESHOLD, 4 << 20)
        };
        // SAFETY: prctl with PR_SET_THP_DISABLE only sets a flag of this process.
        unsafe { prctl(PR_SET_THP_DISABLE, 1 as c_ulong, 0 as c_ulong, 0 as c_ulong, 0 as c_ulong) };
        // Memory freed by busy threads, or by threads that ended, goes back to the system
        // only when some thread runs the allocator's collection: after a burst of sessions
        // nothing would, and the process would keep its peak (BENCH.md "Memory under
        // load"). A normal collection returns what was freed over a second ago.
        let _ = std::thread::Builder::new()
            .name("roll-trim".into())
            .stack_size(64 << 10)
            .spawn(|| {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    // SAFETY: mi_collect only returns free memory of the global allocator.
                    unsafe { mi_collect(false) };
                }
            });
        pg_engine::server::set_idle_hook(release_stack);
    }

    /// The allocator's free memory goes back to the system.
    pub fn trim() {
        // SAFETY: mi_collect only returns free memory of the global allocator.
        unsafe { mi_collect(true) };
    }

    /// A connection's thread idle for a while (`server::set_idle_hook`): the stack its
    /// messages' work touched below the wait goes back to the system. Without it every idle
    /// session keeps the deepest stack it ever used, and a profile-guided build's handler
    /// frame alone was about 60 KB a session. Only the stack: the heap stays as it is (an
    /// allocator collection here cost the next statement 50-190 µs, BENCH.md "Modes").
    fn release_stack() {
        if let Some((lo, hi)) = pg_engine::stack::unused_range() {
            // SAFETY: the range is this thread's stack below every live frame (and a margin),
            // which reads as zeros when touched again.
            unsafe { madvise(lo as *mut c_void, hi - lo, MADV_DONTNEED) };
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod idle {
    pub fn setup() {}
}

/// The open-file limit up to its hard limit. One process holds every connection's socket and
/// every database's files (PostgreSQL's backends each have a table of their own, and its file
/// descriptors are virtual past max_files_per_process); at a container's usual soft limit of
/// 1024, a 200-session burst ran it out and accept failed ("Too many open files").
fn raise_open_files() {
    let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: getrlimit / setrlimit read and write the struct passed, nothing else.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 && l.rlim_cur < l.rlim_max {
            l.rlim_cur = l.rlim_max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(dir: &std::path::Path, extra: &[&str]) -> Args {
        let mut argv = vec!["roll-engine", "--data", dir.to_str().unwrap()];
        argv.extend_from_slice(extra);
        Args::try_parse_from(argv).unwrap()
    }

    #[test]
    fn fresh_and_restart_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let first = profile(&args(dir.path(), &[])).unwrap();
        assert_eq!(first, Profile::new(pg_engine::configuration::server_memory()));
        // An ordinary persisted setting must not change resource defaults on restart.
        std::fs::write(dir.path().join(pg_engine::sysconf::AUTO_NAME), "work_mem = '8MB'\n").unwrap();
        assert_eq!(profile(&args(dir.path(), &[])).unwrap(), first);
    }

    #[test]
    fn explicit_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let p = profile(&args(dir.path(), &["--memory-budget-mb", "128"])).unwrap();
        assert_eq!((p.cache_bytes, p.plan_cache_bytes, p.models_bytes), (96 << 20, 32 << 20, 128 << 20));
        let p = profile(&args(dir.path(), &["--memory-budget-mb", "128", "--cache-mb", "8", "--plan-cache-mb", "4", "--idle-close-secs", "7"])).unwrap();
        assert_eq!((p.cache_bytes, p.plan_cache_bytes, p.idle_close), (8 << 20, 4 << 20, Duration::from_secs(7)));
        let p = profile(&args(dir.path(), &["--cache-mb", "0", "--plan-cache-mb", "0"])).unwrap();
        assert_eq!((p.cache_bytes, p.plan_cache_bytes), (0, 0));
    }

    #[test]
    fn old_selectors_rejected() {
        use clap::CommandFactory;
        let help = Args::command().render_long_help().to_string();
        assert!(!help.contains("--mode"));
        for value in ["efficient", "performance"] {
            let err = Args::try_parse_from(["roll-engine", "--mode", value]).err().unwrap();
            assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
            let dir = tempfile::tempdir().unwrap();
            let setting = format!("ROLL.engine_mode={value}");
            assert!(profile(&args(dir.path(), &["-c", &setting])).unwrap_err().to_string().contains("removed"));
            std::fs::write(dir.path().join(pg_engine::sysconf::AUTO_NAME), format!("roll.engine_mode = '{value}'\n")).unwrap();
            // Even an explicit cache override cannot hide a retired persisted selector.
            assert!(profile(&args(dir.path(), &["--cache-mb", "8"])).unwrap_err().to_string().contains("removed"));
        }
    }
}

/// An immediate shutdown: sessions end with the process, without a shutdown checkpoint.
fn quit(engine: &pg_engine::engine::Engine) -> ! {
    pg_engine::server::quit_clients(engine);
    engine.save_statements();
    pg_engine::log::lifecycle::shut_down_immediately(engine);
    pg_engine::log::flush();
    std::process::exit(0);
}

/// While the shutdown runs, SIGINT ends its wait for subscribers and SIGQUIT the process.
fn hurry_on_signals(engine: &pg_engine::engine::Engine) {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
    rt.block_on(async {
        let (Ok(mut int), Ok(mut quit_)) = (signal(SignalKind::interrupt()), signal(SignalKind::quit())) else { return };
        loop {
            tokio::select! {
                _ = int.recv() => engine.hurry_shutdown(Duration::ZERO),
                _ = quit_.recv() => quit(engine),
            }
        }
    });
}
