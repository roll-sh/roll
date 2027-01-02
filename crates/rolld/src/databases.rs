//! roll sqlite and roll mysql in rolld (docs/databases/README.md): their control planes, their
//! data planes' listeners, and the one log of this node that both write through.
//!
//! On a node of its own the catalogs are SQLite files under `--home`. On a cluster backend they are
//! in the shared system database (schemas `sqlite` and `mysql`), each database is served by the
//! holder of its lease, and every listener gets a request there.

use crate::Args;
use crate::products::{Product, Products};
use crate::supervise::Another;
use mysql_control::Mysql;
use mysql_control::cluster::Front;
use pg_storage::StorageConfig;
use roll_workspace::{Kind, Workspace};
use sqlite_control::Sqlite;
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use tenant_control::{Catalog, Control, Usage};
use tenant_log::{Log, LogConfig};
use tokio::net::TcpListener;

pub struct Databases {
    log: Arc<Log>,
    /// What others leave of the node's memory.
    free: Arc<budget::free::Free>,
    pub sqlite: Option<Arc<Sqlite>>,
    pub mysql: Option<Arc<Mysql>>,
    /// rolld's own port of the data API, bound at start, until it's served.
    pub sqlite_listener: Option<TcpListener>,
    mysql_engine: Option<Arc<mysql_control::engine::Engine>>,
    /// Every connection of roll mysql's.
    pub mysql_front: Option<Arc<Front>>,
    /// rolld's own port of MySQL's protocol, bound at start, until it's served.
    pub mysql_listener: Option<TcpListener>,
    own: Arc<Own>,
}

/// What the two products may hold of this node's memory, whatever clients ask: up to 42% of it
/// for both together, beside what else rolld runs (docs/databases/README.md, "What a node gives away").
/// That's the most. What others leave free may be less ([`free`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Room {
    /// What rolld holds for roll sqlite's clients: node, owner, database.
    clients: sqlite_worker::Share,
    /// SQLite's processes, which are databases in use, and what they hold.
    workers: sqlite_worker::Share,
    held: sqlite_worker::Share,
    /// Each of roll sqlite's pages, its commits that aren't in layers yet, roll mysql's blocks, and its commits that aren't in tables yet.
    cache: usize,
    /// What roll mysql writes tables in: flushes, merges, large transactions.
    work: usize,
    /// What roll mysql's connections, sessions and statements hold; past its part a statement goes to disk.
    mysql: budget::Share,
    /// Its sessions that sleep.
    mysql_asleep: budget::Share,
}

impl Room {
    fn of(memory_mb: u64) -> Room {
        let mb = memory_mb as usize;
        let node = (mb / 12).clamp(256, 1024);
        let database = (node / 4).max(128);
        let mysql = (mb / 16).clamp(192, 2048);
        let mysql_database = (mysql / 8).clamp(96, 192);
        let asleep = (mb / 64).clamp(32, 512);
        // (One may have all that a worker ever takes, and another may begin while it ends.)
        let most = (sqlite_worker::Limits::default().memory_bytes as usize + sqlite_worker::FIRST) >> 20;
        let held = (mb / 8).clamp(most, 4096);
        let workers = held / (sqlite_worker::FIRST >> 20);
        Room {
            clients: sqlite_worker::Share { node: node << 20, owner: (node / 2).max(database) << 20, database: database << 20 },
            workers: sqlite_worker::Share { node: workers, owner: (workers / 4).max(4), database: 4 },
            held: sqlite_worker::Share { node: held << 20, owner: (held / 2).max(most) << 20, database: most << 20 },
            cache: (mb / 48).clamp(32, 256) << 20,
            work: (mb / 32).clamp(128, 1024) << 20,
            mysql: budget::Share { node: mysql << 20, owner: (mysql / 4).max(mysql_database) << 20, database: mysql_database << 20 },
            mysql_asleep: budget::Share { node: asleep << 20, owner: (asleep / 8).max(8) << 20, database: (asleep / 16).max(8) << 20 },
        }
    }

    /// How large roll mysql's tables get: a merge takes two and 32 MB, and half of `work` is for merges.
    fn table(&self) -> usize {
        ((self.work / 2).saturating_sub(32 << 20) / 2).clamp(16 << 20, 32 << 20)
    }

    /// What of roll mysql's asks for no memory, as it frees some or is only bounded: its blocks, its commits that aren't in tables yet (there may be twice
    /// as many), what writes tables (half as much again while uploads hang), and sessions that sleep.
    fn never_asks(&self) -> usize {
        self.cache * 2 + self.work / 2 * 3 + self.mysql_asleep.node
    }
}

/// What any database of roll mysql may have, however small its account's plan: enough for statements of a few
/// megabytes, as dumps have them.
const MYSQL_LEAST: usize = 32 << 20;

/// What stays free beside both products, so that a release can start a second rolld: that much, or what this one holds of its own and a little more. It's what the
/// supervisor asks for then ([`crate::supervise::second_needs`]). What a budget gives away when nothing is free comes on top.
const SECOND: usize = 1 << 30;
/// And so much beside that, or where there never is one.
const SPARE: usize = 256 << 20;
/// What the one log of both may hold: what is on its way, and what it keeps for flushes and closings.
const LOG: usize = 128 << 20;

/// What stays free where a supervisor is, for a release's other process, beside this one that holds `own`. `least`: what the budgets that go by
/// this give away though nothing is free.
fn stays(another: Option<Another>, own: u64, least: usize) -> usize {
    match another {
        None => crate::supervise::second_needs(SECOND as u64, own) as usize + least,
        // (It has only just begun, and takes the rest soon.)
        Some(Another::Next(holds)) => SPARE + SECOND.saturating_sub(holds as usize),
        Some(Another::Before) => SPARE,
    }
}

/// What the two may still be given of the node's memory: what is free of it now, without what has to stay free, and without what those take
/// that don't ask (`rest`: the caches, and what writes tables, up to their bounds). (`least`: [`stays`].)
fn free(swaps: bool, least: usize, rest: impl Fn() -> usize + Send + Sync + 'static) -> Arc<budget::free::Free> {
    budget::free::Free::new(move || {
        let stays = if swaps { stays(crate::supervise::another(), crate::supervise::own_memory(std::process::id()).unwrap_or(0), least) } else { SPARE };
        // (Files that aren't on disk yet may lie in what stays for the second: they're there before it is.)
        let (free, now) = crate::supervise::free_memory()?;
        Some(free.saturating_sub(stays).min(now.saturating_sub(SPARE)).saturating_sub(rest()))
    })
}

/// A plan whose limits both products have (`ROLL_DATABASES_PLAN`): one that has none isn't one. (Empty is as if it weren't set.)
pub fn a_plan(s: &str) -> Result<String, String> {
    let has = |product| tenant_control::Limits::of(product, s).is_some();
    if s.is_empty() || has(sqlite_control::PRODUCT) && has(mysql_control::PRODUCT) { Ok(s.into()) } else { Err("free, pro, team or scale; leave it out for no limits".into()) }
}

/// A product's catalog: a file of this node's, or a schema of the cluster's system database.
fn catalog(args: &Args, home: &Path, clustered: bool, product: tenant_control::Product) -> anyhow::Result<Catalog> {
    let db = if clustered {
        let url = args.code.cluster.system_database.clone().or_else(|| args.code.code_database.clone()).filter(|u| !u.is_empty());
        let Some(url) = url else {
            anyhow::bail!("roll {} in a cluster needs the system database (ROLL_SYSTEM_DATABASE): every node must see the same catalog", product.name);
        };
        code_sql::Db::connect(&url, product.name, code_sql::PgOptions { max_connections: args.db_budget()?.databases, ca: args.code.code_db_ca.clone(), ..Default::default() })?
    } else {
        code_sql::Db::open_sqlite(&home.join(format!("{}.db", product.name)), code_sql::SqliteOptions::default())?
    };
    Ok(Catalog::open(db, product)?)
}

/// The account a project's databases are on the bill of. The operator's are on nobody's.
fn account_of(ws: &Workspace, project: &str) -> Result<Option<String>, String> {
    use roll_workspace::orgs::Namespace;
    Ok(match ws.namespace(project).map_err(|e| e.to_string())? {
        Namespace::Operator => None,
        Namespace::Person(a) | Namespace::Org(a) => Some(a),
    })
}

/// Whose a database of `kind` is: the account of the project it's at home in.
pub fn accounts(ws: Arc<Workspace>, kind: Kind) -> impl Fn(&str) -> Option<String> + Send + Sync {
    move |id| {
        let project = ws.home_of(kind, id).ok().flatten()?;
        account_of(&ws, &project).ok().flatten()
    }
}

/// Who hears of what an account's databases do: the person, or the org's owners and admins who can sign in.
fn people_of(ws: &Workspace, account: &str) -> Result<Vec<String>, String> {
    use roll_workspace::{Actor, orgs::OrgRole};
    if !account.starts_with(roll_auth::roles::ORG_PREFIX) {
        return Ok(vec![account.to_string()]);
    }
    let members = ws.org_members(&Actor::operator(), account).map_err(|e| e.to_string())?;
    Ok(members.into_iter().filter(|m| m.role != OrgRole::Member && !m.inactive).map(|m| m.user).collect())
}

fn usage(i: tenant_control::Item) -> roll_billing::Usage {
    roll_billing::Usage {
        key: i.key,
        account: i.account,
        product: i.product.into(),
        // (All of its databases together.)
        resource: i.product.into(),
        description: i.description,
        quantity: i.quantity,
        unit: i.unit.into(),
        amount_nanos: (i.usd * roll_billing::money::NANOS_PER_USD as f64).round() as i64,
        asleep_gb_ms: 0,
        at_ms: i.at_ms,
        floor: None,
    }
}

impl Databases {
    /// `None` with both products off: then there is no log either.
    pub async fn start(args: &Args, home: &Path, storage: &StorageConfig, cluster: &Arc<roll_cluster::Cluster>, on: Products) -> anyhow::Result<Option<Databases>> {
        if !on.on(Product::Sqlite) && !on.on(Product::Mysql) {
            return Ok(None);
        }
        // (`None` where the kernel doesn't say: a developer's machine.)
        let memory_mb = crate::supervise::total_memory_mb();
        let clustered = cluster.backend_name() != "memory";
        anyhow::ensure!(!clustered || !matches!(storage, StorageConfig::Local(_)), "roll sqlite and roll mysql in a cluster need S3 (--s3-bucket): the other nodes can't read a local directory");
        let home = home.join("databases");
        std::fs::create_dir_all(&home)?;
        let node = if clustered { cluster.node_id().to_string() } else { args.node.clone() };
        let log = Log::start(&node, pg_storage::Objects::new_durable(storage)?, LogConfig::default()).await?;
        let memory_mb = memory_mb.unwrap_or(16 << 10);
        let room = Room::of(memory_mb);
        // What the two take without asking: up to their bounds, less what's there already.
        let rest: Arc<OnceLock<Weak<kv_store::Store>>> = Arc::default();
        let (mysql_store, mysql_most) = (rest.clone(), if on.on(Product::Mysql) { room.never_asks() } else { 0 });
        // (Its pages, and its commits.)
        let sqlite_rest: Arc<OnceLock<Weak<sqlite_store::Store>>> = Arc::default();
        let (sqlite_store, sqlite_most) = (sqlite_rest.clone(), if on.on(Product::Sqlite) { room.cache * 2 } else { 0 });
        // (roll mysql has that, and as much again for small things. roll sqlite has it for its workers, none of which is small. What its clients
        // send and are told isn't in this: it's there for seconds, and `SPARE` is enough for it.)
        let least = budget::FLOOR * (2 * on.on(Product::Mysql) as usize + on.on(Product::Sqlite) as usize);
        let free = free(crate::listen::supervised(), least, move || {
            let held = mysql_store.get().and_then(Weak::upgrade).map_or(0, |s| { let s = s.stats(); s.cache.memory_bytes + s.unflushed_bytes });
            // (Commits may be more than their part: an open isn't refused. What they are is asked under their own budget's lock, so that one must
            // never go by what is free.)
            let sqlite_held = sqlite_store.get().and_then(Weak::upgrade).map_or(0, |s| s.cached().min(room.cache) + s.unflushed().0.min(room.cache));
            LOG + sqlite_most.saturating_sub(sqlite_held) + mysql_most.saturating_sub(held)
        });
        // One for both: an owner who is busy in the one has had as much less in the other.
        let cores = budget::cores::Cores::of_machine();
        let domain = |product: &str| args.edge.enabled.then(|| args.edge.hostnames().product_domain(product));
        let region = if args.edge.enabled { args.edge.region.as_str() } else { "local" };

        let mut sqlite_listener = None;
        let sqlite = if on.on(Product::Sqlite) {
            let catalog = catalog(args, &home, clustered, sqlite_control::PRODUCT)?;
            let cache = home.join("sqlite-cache");
            let store = sqlite_store::Store::start(log.clone(), sqlite_store::StoreConfig { memory_bytes: room.cache, unflushed_bytes: room.cache, disk: Some((cache, args.sqlite_cache_mb << 20)), ..Default::default() })?;
            _ = sqlite_rest.set(Arc::downgrade(&store));
            let worker = sqlite_worker::Config { workers: room.workers, held: room.held, free: Some(free.clone()), memory: room.clients, cores: cores.clone(), ..sqlite_worker::Config::new(sqlite_worker::Program::this()?) };
            let address = match domain("sqlite") {
                Some(d) => sqlite_control::Address::Domain(d),
                None => sqlite_control::Address::Shared(format!("http://{}:{}", args.public_host, args.sqlite.port())),
            };
            sqlite_listener = Some(crate::listen::bind(args.sqlite)?);
            Some(Sqlite::new(catalog, store, worker, sqlite_control::engine::IDLE, region, address, budget::counts::connections(memory_mb / 2))?)
        } else {
            None
        };
        let (mut mysql_front, mut mysql_listener, mut mysql_engine) = (None, None, None);
        let mysql = if on.on(Product::Mysql) {
            let catalog = catalog(args, &home, clustered, mysql_control::PRODUCT)?;
            let usage = Usage::new(catalog.clone());
            // (Whatever a crash left there is removed at start, or has no name to begin with.)
            let scratch = home.join("mysql-scratch");
            std::fs::create_dir_all(&scratch)?;
            let disk = args.mysql_scratch_mb << 20;
            let part = |node: u64, of: u64| budget::Share { node: node as usize, owner: (node / of) as usize, database: (node / of) as usize };
            let work = mysql_engine::Work::new(mysql_engine::WorkOptions {
                disk: part(disk, 4),
                statement_memory: (room.mysql.database / 6).min(32 << 20),
                statement_most: room.mysql.database,
                statement_disk: disk / 4,
                ..mysql_engine::WorkOptions::new(&scratch)
            })?;
            let options = kv_store::StoreOptions { spill_bytes: disk / 4, spill_bytes_all: disk, cache_bytes: room.cache, memtables_bytes: room.cache / 2, work_bytes: room.work, table_bytes: room.table(), disk_cache: Some((home.join("mysql-cache"), args.mysql_cache_mb << 20)), spill_dir: Some(home.join("mysql-spill")), ..Default::default() };
            let store = kv_store::Store::new(log.clone(), options)?;
            _ = rest.set(Arc::downgrade(&store));
            let address = match domain("mysql") {
                Some(d) => mysql_control::Address::Domain(d),
                None => mysql_control::Address::Shared { host: args.public_host.clone(), port: args.mysql.port(), tls: false },
            };
            // Behind the edge passwords and data only go over TLS. (How many look up users at once isn't set here: they share questions,
            // mysql-server's `together.rs`, so they take few of the catalog's connections however many they are.)
            let cfg = mysql_server::Config { domain: domain("mysql"), require_tls: args.edge.enabled, scratch, cursors: part(disk / 2, 8), memory: budget::Budget::for_plans(room.mysql, MYSQL_LEAST).beside(&free), asleep: room.mysql_asleep, connections: budget::counts::connections(memory_mb), cores, ..Default::default() };
            let users = mysql_control::users::Users::open(catalog.clone(), address.clone())?;
            let engine = mysql_control::engine::Engine::start(log.clone(), store, work, cfg, catalog.clone(), usage.clone(), users);
            mysql_front = Some(Front::new(&engine, clustered.then(|| cluster.clone()))?);
            mysql_listener = Some(crate::listen::bind(args.mysql)?);
            let mysql = Mysql::new(catalog, usage, log.clone(), engine.clone(), region, address)?;
            let control = Arc::downgrade(&mysql.control);
            engine.paid_by(move |id| control.upgrade().map_or_else(|| tenant_control::Payer { account: id.into(), percent: 100 }, |c| c.payer(id)));
            engine.limited_by(&mysql.control);
            mysql_engine = Some(engine.clone());
            Some(mysql)
        } else {
            None
        };
        let me = Databases { log, free, sqlite, mysql, sqlite_listener, mysql_engine, mysql_front, mysql_listener, own: Arc::default() };
        if clustered {
            me.controls().iter().for_each(|(_, c)| c.join(cluster.clone()));
        }
        tenant_control::spawn_housekeeping(me.controls().into_iter().map(|(_, c)| c).collect());
        Ok(Some(me))
    }

    fn controls(&self) -> Vec<(Kind, Arc<Control>)> {
        let sqlite = self.sqlite.iter().map(|s| (Kind::Sqlite, s.control.clone()));
        sqlite.chain(self.mysql.iter().map(|m| (Kind::Mysql, m.control.clone()))).collect()
    }

    /// Branches are at home in their parents' projects, and a purged database leaves its own.
    pub fn at_home_in(&self, workspace: &Arc<Workspace>) {
        for (kind, control) in self.controls() {
            let follow = branch_follows(workspace.clone(), kind);
            control.on_branch(Box::new(move |parent, branch| follow(&parent.id, &branch.id)));
            let ws = workspace.clone();
            // Those at home in a project, and those on its canvas.
            control.in_project(Box::new(move |project| {
                let mut ids = ws.homes_in(project, kind).map_err(|e| e.to_string())?;
                if let Ok(p) = ws.get(roll_workspace::Scope::All, project) {
                    ids.extend(p.resources.into_iter().filter(|r| r.kind == kind).map(|r| r.r#ref));
                }
                Ok(ids)
            }));
            let ws = workspace.clone();
            control.on_purged(Box::new(move |id| {
                if let Err(e) = ws.forget_resource(kind, id) {
                    tracing::warn!(id, error = %e, "taking a purged database off its project failed");
                }
            }));
        }
    }

    /// The account that pays for a database is its project's: a person, or an org. Its plan says how much
    /// of a node it may take. Without billing that's `plan`'s (`ROLL_DATABASES_PLAN`), and the whole of one account's share for roll's own
    /// once this node has heard that they are ([`Own`]), and for everybody where there's no plan.
    pub fn paid_by(&self, workspace: &Arc<Workspace>, billing: Option<Arc<roll_billing::Billing>>, plan: Option<&str>) {
        for (kind, control) in self.controls() {
            let (ws, plans, own, for_all) = (workspace.clone(), billing.clone(), self.own.clone(), plan.map(str::to_string));
            control.paid_by(Box::new(move |id| {
                let Some(project) = ws.home_of(kind, id).map_err(|e| e.to_string())? else { return Ok(None) };
                let Some(account) = account_of(&ws, &project)? else { return Ok(None) };
                let percent = match &plans {
                    Some(b) => percent_of(Some(&b.terms_of(&account).map_err(|e| e.to_string())?.plan.id)),
                    None => own.percent(&account, for_all.as_deref()),
                };
                Ok(Some(tenant_control::Payer { account, percent }))
            }));
            let ws = workspace.clone();
            control.payers(Box::new(move || {
                let mut of = HashMap::new();
                let mut all = HashMap::new();
                for h in ws.homes(kind).map_err(|e| e.to_string())? {
                    if !of.contains_key(&h.project) {
                        of.insert(h.project.clone(), account_of(&ws, &h.project)?);
                    }
                    if let Some(account) = &of[&h.project] {
                        all.insert(h.r#ref, account.clone());
                    }
                }
                Ok(all)
            }));
            // One that goes to another project while it sleeps is on the new one's bill from that day.
            let c = Arc::downgrade(&control);
            workspace.on_homed(Box::new(move |k, id, _, _| {
                if k == kind && let Some(c) = c.upgrade() && let Err(e) = c.find_payer(id) {
                    tracing::warn!(id, error = e, "who pays for a database that moved is found within a day");
                }
            }));
            if let (Some(prices), Some(billing)) = (tenant_control::PRICES, billing.clone()) {
                control.charges(prices, Box::new(move |items| {
                    let billing = billing.clone();
                    Box::pin(async move { billing.record(&items.into_iter().map(usage).collect::<Vec<_>>()).await.map_err(|e| e.to_string()) })
                }));
            }
        }
    }

    /// What an account may have is its plan's, of each product by itself. Without billing it's what `plan` has, for every account
    /// (`ROLL_DATABASES_PLAN`), or nothing is limited. roll's own accounts never are: `orgs` knows them with billing and without.
    pub fn limited_by(&self, workspace: &Arc<Workspace>, billing: Option<Arc<roll_billing::Billing>>, orgs: &Arc<crate::billing::Orgs>, plan: Option<&str>) {
        use roll_billing::Directory;
        use tenant_control::{Allowance, For, Limits, PRICES};
        /// An account's plan, what it may have, and whether it's at its spend cap.
        type Terms = Arc<dyn Fn(tenant_control::Product, &str) -> Result<(String, Option<Limits>, bool), String> + Send + Sync>;
        let terms: Terms = match (billing, plan) {
            (Some(billing), _) => Arc::new(move |product, account| {
                let terms = billing.terms_of(account).map_err(|e| e.to_string())?;
                let limits = if billing.is_unlimited(account, &terms) { None } else { Limits::of(product, &terms.plan.id) };
                // (What isn't charged for is under no cap.)
                let capped = PRICES.is_some() && match billing.check_spend(account) {
                    Ok(()) => false,
                    Err(roll_billing::Error::SpendCap(_)) => true,
                    Err(e) => return Err(e.to_string()),
                };
                Ok((terms.plan.id, limits, capped))
            }),
            (None, Some(plan)) => {
                let (orgs, plan, known) = (orgs.clone(), plan.to_string(), self.own.clone());
                Arc::new(move |product, account| {
                    // (Neither a person nor an org: a database that nobody pays for, which only the operator makes.)
                    let own = roll_billing::kind_of(account) == "other" || orgs.internal(account)?.is_some();
                    known.heard(account, own);
                    Ok((plan.clone(), if own { None } else { Limits::of(product, &plan).map(Limits::for_all) }, false))
                })
            }
            (None, None) => return,
        };
        for (kind, control) in self.controls() {
            let (ws, terms) = (workspace.clone(), terms.clone());
            let product = control.product();
            control.allowances(Box::new(move |of| {
                let project = match of {
                    For::Project(p) => p.map(str::to_string),
                    For::Database(id) => ws.home_of(kind, id).map_err(|e| e.to_string())?,
                    For::Account(_) => None,
                };
                let account = match (of, project) {
                    (For::Account(a), _) => a.to_string(),
                    (_, None) => return Ok(None),
                    (_, Some(p)) => match account_of(&ws, &p)? {
                        None => return Ok(None),
                        Some(a) => a,
                    },
                };
                let (plan, limits, capped) = terms(product, &account)?;
                Ok(Some(Allowance { account, plan, limits, capped }))
            }));
        }
    }

    /// Who pays is mailed before their databases can't be written any more: a person, or an org's owners and admins. Without a
    /// mailer nobody is, and their pages say it.
    pub fn mailed_by(&self, workspace: &Arc<Workspace>, accounts: &Arc<roll_accounts::Accounts>, web_url: &str) {
        if !accounts.mail_available() {
            return;
        }
        for (_, control) in self.controls() {
            let (ws, accounts) = (workspace.clone(), accounts.clone());
            let page = format!("{}/dashboard/{}", web_url.trim_end_matches('/'), control.product().name);
            control.notifies(page, Box::new(move |account, mail| {
                let (ws, accounts, account) = (ws.clone(), accounts.clone(), account.to_string());
                Box::pin(async move {
                    let people = tokio::task::spawn_blocking(move || people_of(&ws, &account)).await.map_err(|e| e.to_string())??;
                    if people.is_empty() {
                        return Err("it has nobody to mail".to_string());
                    }
                    let mut said = Err("none of its people was mailed".to_string());
                    // (Housekeeping waits 30 s for all of them, and would then not know who was mailed.)
                    let last = tokio::time::Instant::now() + Duration::from_secs(15);
                    for (n, user) in people.iter().enumerate() {
                        if tokio::time::Instant::now() >= last {
                            tracing::warn!(left_out = ?people[n..], "mail goes out too slowly for all of an account's people");
                            break;
                        }
                        match tokio::time::timeout(Duration::from_secs(10), accounts.mail_user(user, &mail.subject, &mail.text)).await {
                            Ok(Ok(())) => said = Ok(()),
                            Ok(Err(e)) => tracing::warn!(user, error = %e, "one of an account's people wasn't mailed"),
                            // (The others wouldn't have one either. Who was mailed before counts.)
                            Err(_) => {
                                tracing::warn!(user, "one of an account's people wasn't mailed, nor those after them: no answer");
                                break;
                            }
                        }
                    }
                    said
                })
            }));
        }
    }

    /// Tokens and passwords found where anyone reads them stop working.
    pub fn revoke_leaked(&self, access: &roll_access::Access) {
        fn said(what: &str, r: tenant_control::Result<Option<String>>) -> Option<String> {
            match r {
                Ok(db) => db.map(|db| format!("{what} of {db}")),
                Err(e) => {
                    tracing::error!(error = %e, "revoking a leaked credential failed");
                    None
                }
            }
        }
        if let Some(s) = self.sqlite.clone() {
            access.on_leaked(roll_auth::credentials::SQLITE_TOKEN_PREFIX, move |secret, _| said("a roll sqlite token", s.tokens().revoke_leaked(secret)));
        }
        if let Some(m) = self.mysql.clone() {
            access.on_leaked(roll_auth::credentials::MYSQL_PASSWORD_PREFIX, move |secret, _| said("a roll mysql user's password", m.revoke_leaked(secret)));
        }
    }

    /// `/v1/sqlite` and `/v1/mysql`.
    pub fn routes(&self) -> axum::Router {
        let mut r = axum::Router::new();
        if let Some(s) = &self.sqlite {
            r = r.merge(sqlite_control::api::router(s.clone()));
        }
        if let Some(m) = &self.mysql {
            r = r.merge(mysql_control::api::router(m.clone()));
        }
        r
    }

    /// roll sqlite's data API, for any database.
    pub fn sqlite_data(&self) -> Option<axum::Router> {
        self.sqlite.clone().map(sqlite_control::data::router)
    }

    /// What other nodes forward here (their databases are open on this one).
    pub fn internal(&self, router: axum::Router) -> axum::Router {
        let mut router = router;
        if let Some(s) = self.sqlite.as_ref().filter(|s| s.control.cluster().is_some()) {
            router = router.merge(sqlite_control::data::internal_router(s.clone()));
        }
        if let Some(m) = self.mysql.as_ref().filter(|m| m.control.cluster().is_some()) {
            router = router.merge(mysql_control::api::internal_router(m.clone()));
        }
        router
    }

    /// While rolld's API finishes its requests: a client whose socket just breaks can't know whether its last
    /// commit was stored, and some send it again.
    pub async fn drain(&self, most: Duration) {
        if let Some(s) = &self.sqlite
            && tokio::time::timeout(most, s.drain()).await.is_err()
        {
            tracing::warn!(most_s = most.as_secs(), "roll sqlite: statements over WebSockets are cut: they take longer than this node has to stop");
        }
    }

    /// Once this node has given its databases away, and before the edge closes what is left: roll mysql's clients go when nobody
    /// waits for anything on their connection, and who waited for their database hears its next owner.
    pub async fn close_clients(&self, most: Duration) {
        if let Some(f) = self.mysql_front.clone() {
            // (It runs on when the time is over: a database isn't to be left half closed.)
            let ends = tokio::spawn(async move { f.shutdown_within(most).await });
            let _ = tokio::time::timeout(most, ends).await;
        }
    }

    /// What whoever runs roll has to hear of (docs/databases/README.md, "What to watch"). Asks the catalog.
    pub fn signals(&self) -> impl Fn() -> crate::logs::DatabaseSignals + Send + Sync + 'static {
        let (log, free, controls, mysql) = (self.log.clone(), self.free.clone(), self.controls(), self.mysql_engine.clone());
        move || crate::logs::DatabaseSignals {
            node_full: free.full_since_last(),
            mysql: mysql.as_ref().map(|m| (m.signals(), mysql_server::worst_since_last())),
            store_wait: log.waiting_for().unwrap_or_default(),
            garbage_stopped_ms: controls.iter().filter_map(|(_, c)| c.catalog.garbage_stopped_ms().ok().flatten()).min(),
            restoring: controls.iter().filter_map(|(_, c)| c.catalog.restoring_now().ok()).fold((0, None), |(n, since), (more, its)| (n + more as u64, since.into_iter().chain(its).min())),
        }
    }

    /// What both hold of this node's memory, by part, and what they may still be given of it ([`free`]). (Sessions of roll mysql's that sleep are in a
    /// budget of their own, and not in this.)
    pub fn holds(&self) -> crate::logs::Memory {
        fn of<T: Send + Sync + 'static>(t: &Arc<T>, name: &'static str, held: fn(&T) -> usize) -> crate::logs::Holds {
            let t = Arc::downgrade(t);
            (name, Box::new(move || Some(held(&*t.upgrade()?) as u64)))
        }
        let mut all = crate::logs::Memory::default();
        if let Some(m) = &self.mysql_engine {
            all.held.extend([of(m, "mysql_clients", |m| m.holds().clients), of(m, "mysql_blocks", |m| m.holds().blocks), of(m, "mysql_unflushed", |m| m.holds().unflushed)]);
        }
        if let Some(s) = self.sqlite.as_ref().map(|s| &s.engine) {
            all.held.extend([of(s, "sqlite_clients", |s| s.holds().clients), of(s, "sqlite_pages", |s| s.holds().pages), of(s, "sqlite_unflushed", |s| s.holds().unflushed)]);
            all.beside.push(of(s, "sqlite_workers", |s| s.holds().workers));
        }
        // (Asked anew: what is known is from when somebody last wanted memory, which at rest may be long ago.)
        let free = Arc::downgrade(&self.free);
        all.more = Some(("databases", Box::new(move || {
            let free = free.upgrade()?;
            free.look();
            // (As much as there can be is what it says where the system doesn't tell.)
            Some(free.more()).filter(|n| *n < usize::MAX).map(|n| n as u64)
        })));
        all
    }

    /// Stores what is left to store, within `limit`. What databases acknowledged is stored already.
    pub async fn shutdown(&self, limit: Duration) -> anyhow::Result<()> {
        // Connections end and databases are let go, which their counts are of. A statement that still
        // runs doesn't take the time those counts and the log need: letting go runs on beside them.
        if let Some(f) = self.mysql_front.clone() {
            let ends = tokio::spawn(async move { f.shutdown().await });
            if tokio::time::timeout(limit.saturating_sub(LAST), ends).await.is_err() {
                tracing::warn!("mysql: some connections still run at shutdown; they end with the process");
            }
        }
        for (_, c) in self.controls() {
            c.shutdown().await;
        }
        self.log.flush().await?;
        Ok(())
    }
}

/// Which accounts are roll's own, where there's no billing to say so. Who pays for a database is asked at every login: this answers
/// without asking anybody. Whoever asks what an account may do ([`Databases::limited_by`]), as each database that is opened does and
/// about every minute after it, remembers here what they heard.
#[derive(Default)]
struct Own(Mutex<HashMap<String, Instant>>);

impl Own {
    /// How long it's remembered.
    const KNOWN: Duration = Duration::from_secs(3600);

    fn heard(&self, account: &str, own: bool) {
        let now = Instant::now();
        let mut known = self.0.lock().unwrap_or_else(|e| e.into_inner());
        known.retain(|_, until| *until > now);
        if own {
            known.insert(account.to_string(), now + Self::KNOWN);
        } else {
            known.remove(account);
        }
    }

    /// How much `account` has of what one may have of a node, where every other has `plan`'s part.
    fn percent(&self, account: &str, plan: Option<&str>) -> u8 {
        let own = self.0.lock().unwrap_or_else(|e| e.into_inner()).get(account).is_some_and(|until| *until > Instant::now());
        percent_of(plan.filter(|_| !own))
    }
}

/// How much of what one account may have of a node a plan gives.
fn percent_of(plan: Option<&str>) -> u8 {
    match plan {
        Some("free") => 25,
        Some("pro") => 50,
        _ => 100,
    }
}

/// What [`Databases::shutdown`] keeps of its time for the counts and the log.
const LAST: Duration = Duration::from_secs(4);

/// How long a client may take to send a request's headers.
const HEADERS: Duration = Duration::from_secs(30);
/// Connections from one network that haven't shown a token yet.
const STRANGERS: usize = 64;

/// Serve roll sqlite's data API on rolld's own port, for good. A connection counts for its network until
/// a request on it had a token that opens something.
pub async fn serve_data(listener: TcpListener, data: axum::Router) -> anyhow::Result<()> {
    use axum::http::{Request, StatusCode};
    use hyper_util::rt::{TokioIo, TokioTimer};
    use tower::ServiceExt;
    let strangers = Arc::new(Strangers::default());
    loop {
        let (socket, peer) = match listener.accept().await {
            Ok(a) => a,
            Err(e) => {
                // Out of file descriptors, most likely.
                tracing::warn!(error = %e, "sqlite: accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Some(place) = strangers.enter(peer.ip()) else { continue };
        let _ = socket.set_nodelay(true);
        let (data, place) = (data.clone(), Arc::new(Mutex::new(Some(place))));
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| {
                let (data, place) = (data.clone(), place.clone());
                async move {
                    let token = roll_auth::bearer(req.headers()).is_some();
                    let answer = data.oneshot(req.map(axum::body::Body::new)).await?;
                    if token && answer.status() != StatusCode::UNAUTHORIZED {
                        place.lock().unwrap().take();
                    }
                    Ok::<_, std::convert::Infallible>(answer)
                }
            });
            let served = hyper::server::conn::http1::Builder::new().timer(TokioTimer::new()).header_read_timeout(HEADERS).serve_connection(TokioIo::new(socket), service).with_upgrades();
            if let Err(e) = served.await {
                tracing::debug!(%peer, error = %e, "sqlite: a connection ended");
            }
        });
    }
}

/// How many connections each network has among those nobody knows.
#[derive(Default)]
struct Strangers(Mutex<HashMap<IpAddr, usize>>);

struct Place {
    of: Arc<Strangers>,
    network: IpAddr,
}

impl Strangers {
    fn enter(self: &Arc<Self>, from: IpAddr) -> Option<Place> {
        // Whoever has an IPv6 address has the whole /64.
        let network = match from.to_canonical() {
            IpAddr::V6(a) => IpAddr::V6((u128::from(a) >> 64 << 64).into()),
            v4 => v4,
        };
        let mut all = self.0.lock().unwrap();
        let n = all.entry(network).or_default();
        if *n >= STRANGERS {
            return None;
        }
        *n += 1;
        Some(Place { of: self.clone(), network })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut all = self.of.0.lock().unwrap();
        if let Some(n) = all.get_mut(&self.network) {
            *n -= 1;
            if *n == 0 {
                all.remove(&self.network);
            }
        }
    }
}

/// Puts a branch at home in its parent's workspace project: a copy of the project's data is the
/// project's (docs/members.md, "The canvas rule"). Its home only, not the canvas: previews and
/// environments with data of their own make branches all day, and the home is what people's rules
/// read. An error undoes the branch.
pub fn branch_follows(ws: Arc<Workspace>, kind: Kind) -> impl Fn(&str, &str) -> Result<(), String> + Send + Sync {
    move |parent, branch| {
        let home = || -> roll_workspace::Result<()> {
            let Some(project) = ws.home_of(kind, parent)? else { return Ok(()) };
            ws.set_home(&roll_workspace::Actor::operator(), &project, kind, branch, true)?;
            match ws.home_of(kind, branch)? {
                Some(p) if p == project => Ok(()),
                other => Err(roll_workspace::Error::Conflict(format!("its home is {other:?}, not {project}"))),
            }
        };
        steps::aside(home).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Room stays for the next release's process, and for what it still takes once it's there. The one before takes nothing more.
    #[test]
    fn what_stays_free_is_for_who_still_takes_memory() {
        let mb = |n: u64| n << 20;
        let stay = |another, own| stays(another, mb(own), 2 * budget::FLOOR) >> 20;
        assert_eq!((stay(None, 300), stay(None, 1_350)), (1_024 + 128, 1_414 + 128));
        assert_eq!((stay(Some(Another::Next(mb(80))), 1_350), stay(Some(Another::Next(mb(1_200))), 1_350)), (256 + 944, 256));
        assert_eq!(stay(Some(Another::Before), 300), 256);
    }

    /// What a statement of roll mysql builds while it is bound is bounded by what the allocator counted.
    #[test]
    fn the_allocator_counts_what_a_thread_holds() {
        assert!(thread_heap::counts());
    }

    #[test]
    fn a_network_has_so_many_connections_nobody_knows() {
        let all = Arc::new(Strangers::default());
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let mut held: Vec<Place> = (0..STRANGERS).map(|i| all.enter(ip(&format!("2001:db8::{i:x}"))).unwrap()).collect();
        assert!(all.enter(ip("2001:db8::ffff:1")).is_none(), "the same /64");
        assert!(all.enter(ip("2001:db8:0:1::1")).is_some() && all.enter(ip("10.0.0.1")).is_some());
        held.pop();
        assert!(all.enter(ip("2001:db8::ffff:1")).is_some());
        drop(held);
        assert!(all.0.lock().unwrap().is_empty());
    }

    /// Without billing every account has the setting's part of a node, but roll's own once somebody heard that they are, for as long as
    /// that's so. Without the setting all have the whole.
    #[test]
    fn a_free_accounts_part_is_a_quarter_and_rolls_own_is_whole() {
        let own = Own::default();
        assert_eq!((own.percent("usr_ada", Some("free")), own.percent("usr_root", Some("free")), own.percent("usr_ada", None)), (25, 25, 100));
        own.heard("usr_ada", false);
        own.heard("usr_root", true);
        assert_eq!((own.percent("usr_ada", Some("free")), own.percent("usr_root", Some("free"))), (25, 100));
        own.heard("usr_root", false);
        assert_eq!(own.percent("usr_root", Some("free")), 25);
        assert!(own.0.lock().unwrap().is_empty());
    }

    /// Both products' worst case beside everything else rolld runs, on the fleet's nodes and larger ones.
    #[test]
    fn what_a_node_gives_away_fits_it() {
        for mb in [3_800, 8_000, 16_000, 64_000] {
            let r = Room::of(mb);
            let all = (r.clients.node >> 20) + (r.held.node >> 20) + 4 * (r.cache >> 20) + (r.work >> 20) * 3 / 2 + (r.mysql.node >> 20) + (r.mysql_asleep.node >> 20);
            assert!(all as u64 <= mb * 42 / 100, "{all} MB of {mb}");
            assert!(r.mysql.database >= 96 << 20 && r.mysql.owner >= r.mysql.database && r.mysql.node >= 2 * r.mysql.owner);
            assert!(r.work / 2 >= 2 * r.table() + (32 << 20), "a merge has room in its part");
            // The largest request there is, with its values and its answer.
            assert!(r.clients.database >= 128 << 20 && r.clients.owner >= r.clients.database && r.clients.node >= r.clients.owner);
        }
    }
}
